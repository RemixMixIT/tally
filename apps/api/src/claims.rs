//! Claim flags on a transaction or a pending receipt.
//!
//! A row stores a JSON array. New choices are `Not claiming`, `RemixMix`, and
//! `Cencora`. RemixMix and Cencora may both be set (a dual claim). Not claiming
//! is exclusive. An empty column is not yet decided, which is a different state
//! from Not claiming. A stored `Client-X` value is still read and is not rewritten.

use serde_json::Value;

pub const REMIXMIX: &str = "RemixMix";
pub const CLIENT: &str = "Cencora";
/// Stored client flag from before B22. Reads still honour it. Writes keep this
/// spelling when it is the value already stored, and do not rename it to Cencora.
pub const CLIENT_LEGACY: &str = "Client-X";
pub const NOT_CLAIMING: &str = "Not claiming";

pub fn is_client_flag(flag: &str) -> bool {
    let flag = flag.trim();
    flag == CLIENT || flag == CLIENT_LEGACY
}

pub fn is_client_party(party: &str) -> bool {
    party == CLIENT || party == CLIENT_LEGACY
}

/// Label shown on a pack or export. A stored Client-X party still reads as Cencora.
pub fn party_label(party: &str) -> &str {
    if party == CLIENT_LEGACY {
        CLIENT
    } else {
        party
    }
}

/// Canonical order: Not claiming alone, otherwise RemixMix then the client token.
/// Empty input clears the column (not yet decided). Not claiming combined with
/// RemixMix or a client flag is rejected. A stored Client-X token is kept as
/// Client-X. Duplicates collapse. Unknown values are rejected.
pub fn normalize_claim_flags(flags: &[String]) -> Result<Option<String>, String> {
    let mut remix = false;
    let mut client_new = false;
    let mut client_legacy = false;
    let mut not_claiming = false;
    for flag in flags {
        match flag.trim() {
            "" => {}
            REMIXMIX => remix = true,
            CLIENT => client_new = true,
            CLIENT_LEGACY => client_legacy = true,
            NOT_CLAIMING => not_claiming = true,
            other => return Err(format!("unknown claim flag: {other}")),
        }
    }
    let client = client_new || client_legacy;
    if not_claiming && (remix || client) {
        return Err("Not claiming cannot be combined with RemixMix or Cencora".into());
    }
    if not_claiming {
        let out = vec![NOT_CLAIMING];
        return Ok(Some(
            serde_json::to_string(&out).expect("string vec serialises"),
        ));
    }
    let mut out: Vec<&str> = Vec::new();
    if remix {
        out.push(REMIXMIX);
    }
    if client_legacy {
        out.push(CLIENT_LEGACY);
    } else if client_new {
        out.push(CLIENT);
    }
    if out.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        serde_json::to_string(&out).expect("string vec serialises"),
    ))
}

/// Combine two stored flag lists. A RemixMix or client flag wins over Not claiming
/// so copying one row onto another does not clear a recorded claim.
pub fn union_claim_flags(left: &[String], right: &[String]) -> Result<Option<String>, String> {
    let mut union = Vec::new();
    for flag in left.iter().chain(right.iter()) {
        if !union.iter().any(|existing: &String| existing == flag) {
            union.push(flag.clone());
        }
    }
    let claiming = union
        .iter()
        .any(|flag| flag == REMIXMIX || is_client_flag(flag));
    if claiming {
        union.retain(|flag| flag != NOT_CLAIMING);
    }
    normalize_claim_flags(&union)
}

/// Read a stored JSON array. A missing or unreadable value is no flags.
/// Values are returned as stored so an older spelling is not rewritten on read.
pub fn parse_stored(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Array(items)) => items
            .into_iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

pub fn is_dual(flags: &[String]) -> bool {
    flags.iter().any(|f| f == REMIXMIX) && flags.iter().any(|f| is_client_flag(f))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Crypto;
    use crate::db::Db;
    use base64::engine::general_purpose::STANDARD as B64STD;
    use base64::Engine;

    #[test]
    fn normalise_orders_and_rejects() {
        assert_eq!(normalize_claim_flags(&[]).unwrap(), None);
        assert_eq!(
            normalize_claim_flags(&[REMIXMIX.into()])
                .unwrap()
                .as_deref(),
            Some("[\"RemixMix\"]")
        );
        assert_eq!(
            normalize_claim_flags(&[" Client-X ".into(), "Client-X".into()])
                .unwrap()
                .as_deref(),
            Some("[\"Client-X\"]")
        );
        assert_eq!(
            normalize_claim_flags(&["Client-X".into(), "RemixMix".into(), "RemixMix".into()])
                .unwrap()
                .as_deref(),
            Some("[\"RemixMix\",\"Client-X\"]")
        );
        assert_eq!(
            normalize_claim_flags(&[CLIENT.into(), REMIXMIX.into()])
                .unwrap()
                .as_deref(),
            Some("[\"RemixMix\",\"Cencora\"]")
        );
        assert_eq!(
            normalize_claim_flags(&[NOT_CLAIMING.into()])
                .unwrap()
                .as_deref(),
            Some("[\"Not claiming\"]")
        );
        assert!(normalize_claim_flags(&[NOT_CLAIMING.into(), REMIXMIX.into()]).is_err());
        assert!(normalize_claim_flags(&[NOT_CLAIMING.into(), CLIENT.into()]).is_err());
        assert!(normalize_claim_flags(&[NOT_CLAIMING.into(), CLIENT_LEGACY.into()]).is_err());
        assert!(normalize_claim_flags(&["remixmix".into()]).is_err());
        assert!(normalize_claim_flags(&["Other".into()]).is_err());
    }

    #[test]
    fn not_claiming_does_not_wipe_a_claim_when_the_rows_are_combined() {
        let claim = union_claim_flags(
            &parse_stored(Some("[\"Not claiming\"]")),
            &parse_stored(Some("[\"RemixMix\",\"Cencora\"]")),
        )
        .unwrap();
        assert_eq!(claim.as_deref(), Some("[\"RemixMix\",\"Cencora\"]"));
        let only = union_claim_flags(&parse_stored(Some("[\"Not claiming\"]")), &[]).unwrap();
        assert_eq!(only.as_deref(), Some("[\"Not claiming\"]"));
        let legacy = union_claim_flags(
            &parse_stored(Some("[\"Client-X\"]")),
            &parse_stored(Some("[\"Cencora\"]")),
        )
        .unwrap();
        assert_eq!(legacy.as_deref(), Some("[\"Client-X\"]"));
    }

    #[test]
    fn dual_needs_both_canonical_flags() {
        assert!(!is_dual(&parse_stored(Some("[\"RemixMix\"]"))));
        assert!(!is_dual(&parse_stored(Some("[\"remixmix\"]"))));
        assert!(is_dual(&parse_stored(Some("[\"RemixMix\",\"Client-X\"]"))));
    }

    async fn test_db() -> Db {
        let crypto = Crypto::from_b64(&B64STD.encode([7u8; 32])).unwrap();
        let database = libsql::Builder::new_local(":memory:")
            .build()
            .await
            .unwrap();
        let conn = database.connect().unwrap();
        crate::migrate::run(&conn).await.unwrap();
        Db {
            conn: std::sync::Arc::new(conn),
            crypto,
        }
    }

    async fn flag_json(db: &Db, id: i64) -> Option<String> {
        let mut rows = db
            .conn
            .query(
                "SELECT claim_flags, claim_pack_id, claim_pack_id_2 FROM transactions WHERE id = ?1",
                libsql::params![id],
            )
            .await
            .unwrap();
        let row = rows.next().await.unwrap().unwrap();
        assert!(row.get::<Option<String>>(1).unwrap().is_none());
        assert!(row.get::<Option<String>>(2).unwrap().is_none());
        row.get(0).unwrap()
    }

    #[tokio::test]
    async fn marks_one_remixmix_one_client_and_one_dual() {
        let db = test_db().await;
        let account = db
            .create_manual_account("Smile", "current", None)
            .await
            .unwrap();
        let mut ids = Vec::new();
        for (pid, desc) in [("b7-a", "TRAIN"), ("b7-b", "HOTEL"), ("b7-c", "TAXI")] {
            let id = db
                .upsert_transaction(
                    account.id,
                    pid,
                    1_700_000_000,
                    desc,
                    1000,
                    "GBP",
                    false,
                    false,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                )
                .await
                .unwrap();
            ids.push(id);
        }

        let remix = normalize_claim_flags(&[REMIXMIX.into()]).unwrap();
        let client = normalize_claim_flags(&[CLIENT.into()]).unwrap();
        let both = normalize_claim_flags(&[CLIENT.into(), REMIXMIX.into()]).unwrap();
        assert!(db
            .update_transaction_claim_flags(ids[0], remix.as_deref())
            .await
            .unwrap());
        assert!(db
            .update_transaction_claim_flags(ids[1], client.as_deref())
            .await
            .unwrap());
        assert!(db
            .update_transaction_claim_flags(ids[2], both.as_deref())
            .await
            .unwrap());

        assert_eq!(
            flag_json(&db, ids[0]).await.as_deref(),
            Some("[\"RemixMix\"]")
        );
        assert_eq!(
            flag_json(&db, ids[1]).await.as_deref(),
            Some("[\"Cencora\"]")
        );
        assert_eq!(
            flag_json(&db, ids[2]).await.as_deref(),
            Some("[\"RemixMix\",\"Cencora\"]")
        );

        let dual = db.get_transaction(ids[2]).await.unwrap().unwrap();
        assert!(is_dual(&dual.claim_flags));
        assert_eq!(dual.claim_flags, vec![REMIXMIX, CLIENT]);

        let only = [account.id];
        let before = db
            .count_transactions_filtered(Some(&only), None, None, None)
            .await
            .unwrap();
        db.upsert_transaction(
            account.id,
            "b7-c",
            1_700_000_100,
            "TAXI UPDATED",
            1250,
            "GBP",
            false,
            false,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let after = db
            .count_transactions_filtered(Some(&only), None, None, None)
            .await
            .unwrap();
        assert_eq!(before, 3);
        assert_eq!(after, 3);
        let again = db.get_transaction(ids[2]).await.unwrap().unwrap();
        assert_eq!(again.description, "TAXI UPDATED");
        assert_eq!(again.amount_cents, 1250);
        assert!(is_dual(&again.claim_flags));
        assert_eq!(
            flag_json(&db, ids[2]).await.as_deref(),
            Some("[\"RemixMix\",\"Cencora\"]")
        );

        let receipt_id = db
            .insert_pending_receipt(
                "immich-photo-1",
                Some(1250),
                Some(1_700_000_000),
                "unmatched",
            )
            .await
            .unwrap();
        assert!(db
            .update_pending_receipt_claim_flags(receipt_id, both.as_deref())
            .await
            .unwrap());
        let receipt = db.get_pending_receipt(receipt_id).await.unwrap().unwrap();
        assert!(is_dual(&receipt.claim_flags));
        assert_eq!(receipt.status, "unmatched");
        assert!(receipt.linked_transaction_id.is_none());
    }

    #[tokio::test]
    async fn saving_matched_receipt_details_keeps_the_link_and_the_claim() {
        let db = test_db().await;
        let account = db
            .create_manual_account("Tide", "business_current", None)
            .await
            .unwrap();
        let day = 1_700_000_000_i64;
        let txn = db
            .upsert_transaction(
                account.id, "keep-1", day, "SHOP", 1500, "GBP", false, false, None, None, None,
                None, None, None,
            )
            .await
            .unwrap();
        let receipt_id = db
            .insert_pending_receipt("photo-keep", Some(1500), Some(day), "matched")
            .await
            .unwrap();
        let both = normalize_claim_flags(&[REMIXMIX.into(), CLIENT.into()]).unwrap();
        db.conn
            .execute(
                "UPDATE pending_receipt
                 SET linked_transaction_id = ?1, payment_kind = 'account',
                     account_scope = 'business', extracted_supplier = 'Shop', claim_flags = ?2
                 WHERE id = ?3",
                libsql::params![txn, both.clone(), receipt_id],
            )
            .await
            .unwrap();
        let saved = db
            .apply_manual_details(
                receipt_id,
                crate::receipt::ManualDetails {
                    amount_cents: Some(1500),
                    date_utc: Some(day),
                    supplier: Some("Shop".into()),
                    payment: crate::receipt::PaymentKind::Account,
                    scope: crate::receipt::AccountScope::Business,
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.status, "matched");
        assert_eq!(saved.linked_transaction_id, Some(txn));
        assert_eq!(
            saved.claim_flags,
            vec![REMIXMIX.to_string(), CLIENT.to_string()]
        );
    }

    #[tokio::test]
    async fn a_stored_client_x_flag_is_not_renamed() {
        let db = test_db().await;
        let account = db
            .create_manual_account("Smile", "current", None)
            .await
            .unwrap();
        let id = db
            .upsert_transaction(
                account.id,
                "legacy-1",
                1_700_000_000,
                "TAXI",
                900,
                "GBP",
                false,
                false,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let legacy = normalize_claim_flags(&[CLIENT_LEGACY.into(), REMIXMIX.into()]).unwrap();
        assert_eq!(legacy.as_deref(), Some("[\"RemixMix\",\"Client-X\"]"));
        assert!(db
            .update_transaction_claim_flags(id, legacy.as_deref())
            .await
            .unwrap());
        assert_eq!(
            flag_json(&db, id).await.as_deref(),
            Some("[\"RemixMix\",\"Client-X\"]")
        );
        let row = db.get_transaction(id).await.unwrap().unwrap();
        assert!(is_dual(&row.claim_flags));
        assert!(row.claim_flags.iter().any(|flag| flag == CLIENT_LEGACY));
        assert!(!row.claim_flags.iter().any(|flag| flag == CLIENT));
    }
}
