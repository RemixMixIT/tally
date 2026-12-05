//! Claim flags and purpose on a transaction or a pending receipt.
//!
//! Purpose is one choice: Personal, RemixMix, or Cencora. Empty means not yet
//! decided. Packs are worked out from that purpose and the account that paid.
//! The B22 JSON flags stay on the row and are not rewritten by a purpose save.
//! A stored `Client-X` value is still read and is not renamed.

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

pub const PURPOSE_PERSONAL: &str = "Personal";
pub const PURPOSE_REMIX: &str = "RemixMix";
pub const PURPOSE_CENCORA: &str = "Cencora";

pub const SUMMARY_NOT_DECIDED: &str = "Nothing chosen yet.";
pub const SUMMARY_NO_CLAIM: &str = "No claim.";
pub const SUMMARY_BUSINESS: &str = "Business expense, no claim";
pub const SUMMARY_REMIX: &str = "Claim from RemixMix";
pub const SUMMARY_BOTH: &str =
    "Claim from RemixMix and a Cencora claim. Counted once.";
pub const SUMMARY_CLIENT: &str = "Cencora claim";
pub const SUMMARY_WAITING: &str = "Waiting on payment account";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Personal,
    RemixMix,
    Cencora,
}

/// Whether the paying account is a business account, a personal account, or not known yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayingSide {
    Business,
    Personal,
    Unknown,
}

impl PayingSide {
    pub fn as_str(self) -> &'static str {
        match self {
            PayingSide::Business => "business",
            PayingSide::Personal => "personal",
            PayingSide::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DerivedClaim {
    pub remixmix: bool,
    pub cencora: bool,
    pub summary: &'static str,
}

/// Read a stored purpose. Blank or unknown is not yet decided.
pub fn parse_purpose(raw: Option<&str>) -> Option<Purpose> {
    match raw.map(str::trim).filter(|s| !s.is_empty())? {
        PURPOSE_PERSONAL => Some(Purpose::Personal),
        PURPOSE_REMIX => Some(Purpose::RemixMix),
        PURPOSE_CENCORA => Some(Purpose::Cencora),
        _ => None,
    }
}

/// Store a purpose. Empty clears it. Anything else is rejected.
pub fn normalize_purpose(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    match raw {
        PURPOSE_PERSONAL | PURPOSE_REMIX | PURPOSE_CENCORA => Ok(Some(raw.to_string())),
        _ => Err("purpose must be Personal, RemixMix, or Cencora".into()),
    }
}

/// Map a stored B22 flag list onto a purpose. Not claiming wins, then any client tick.
pub fn purpose_from_stored_flags(flags: &[String]) -> Option<&'static str> {
    let not_claiming = flags.iter().any(|flag| flag == NOT_CLAIMING);
    let client = flags.iter().any(|flag| is_client_flag(flag));
    let remix = flags.iter().any(|flag| flag == REMIXMIX);
    if not_claiming {
        Some(PURPOSE_PERSONAL)
    } else if client {
        Some(PURPOSE_CENCORA)
    } else if remix {
        Some(PURPOSE_REMIX)
    } else {
        None
    }
}

/// Tally's own account type decides when it is one of the canonical types.
/// Otherwise Tide and Capital on Tap are business, and every other account is personal.
pub fn account_is_business(
    account_type: Option<&str>,
    display_name: &str,
    custom_display_name: Option<&str>,
) -> bool {
    if let Some(raw) = account_type.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = raw.to_ascii_lowercase();
        if crate::account_types::is_canonical(&lower) {
            return lower.starts_with("business");
        }
    }
    let blob = format!(
        "{display_name} {}",
        custom_display_name.unwrap_or("")
    )
    .to_ascii_lowercase();
    blob.contains("tide") || blob.contains("capital on tap") || blob.contains("capitalontap")
}

pub fn paying_side_of_account(
    account_type: Option<&str>,
    display_name: &str,
    custom_display_name: Option<&str>,
) -> PayingSide {
    if account_is_business(account_type, display_name, custom_display_name) {
        PayingSide::Business
    } else {
        PayingSide::Personal
    }
}

/// A linked transaction uses that account. Cash with no link is personal.
/// Payment not set, or a card that is still unmatched and has no business/personal
/// account chosen, is not known yet.
pub fn paying_side_of_receipt(
    linked: bool,
    linked_is_business: Option<bool>,
    payment_kind: Option<&str>,
    account_scope: Option<&str>,
) -> PayingSide {
    if linked {
        return match linked_is_business {
            Some(true) => PayingSide::Business,
            Some(false) => PayingSide::Personal,
            None => PayingSide::Unknown,
        };
    }
    match payment_kind
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "" | "unknown" => PayingSide::Unknown,
        "cash" => PayingSide::Personal,
        "account" => match account_scope.unwrap_or("").trim().to_ascii_lowercase().as_str() {
            "business" => PayingSide::Business,
            "personal" => PayingSide::Personal,
            _ => PayingSide::Unknown,
        },
        _ => PayingSide::Unknown,
    }
}

pub fn derive_claim(purpose: Option<Purpose>, paying: PayingSide) -> DerivedClaim {
    let Some(purpose) = purpose else {
        return DerivedClaim {
            remixmix: false,
            cencora: false,
            summary: SUMMARY_NOT_DECIDED,
        };
    };
    match (purpose, paying) {
        (Purpose::Personal, _) => DerivedClaim {
            remixmix: false,
            cencora: false,
            summary: SUMMARY_NO_CLAIM,
        },
        (Purpose::RemixMix, PayingSide::Business) => DerivedClaim {
            remixmix: false,
            cencora: false,
            summary: SUMMARY_BUSINESS,
        },
        (Purpose::RemixMix, PayingSide::Personal) => DerivedClaim {
            remixmix: true,
            cencora: false,
            summary: SUMMARY_REMIX,
        },
        (Purpose::RemixMix, PayingSide::Unknown) => DerivedClaim {
            remixmix: false,
            cencora: false,
            summary: SUMMARY_WAITING,
        },
        (Purpose::Cencora, PayingSide::Personal) => DerivedClaim {
            remixmix: true,
            cencora: true,
            summary: SUMMARY_BOTH,
        },
        (Purpose::Cencora, PayingSide::Business) => DerivedClaim {
            remixmix: false,
            cencora: true,
            summary: SUMMARY_CLIENT,
        },
        (Purpose::Cencora, PayingSide::Unknown) => DerivedClaim {
            remixmix: false,
            cencora: false,
            summary: SUMMARY_WAITING,
        },
    }
}

/// Pack flags for a stored purpose. `None` means no purpose is stored, so the
/// caller keeps the B22 ticks. `Some` is the derived list, which may be empty.
pub fn purpose_pack_flags(purpose: Option<&str>, paying: PayingSide) -> Option<Vec<String>> {
    let purpose = parse_purpose(purpose)?;
    let derived = derive_claim(Some(purpose), paying);
    let mut flags = Vec::new();
    if derived.remixmix {
        flags.push(REMIXMIX.to_string());
    }
    if derived.cencora {
        flags.push(CLIENT.to_string());
    }
    Some(flags)
}

pub async fn linked_business_map(
    db: &crate::db::Db,
) -> anyhow::Result<std::collections::HashMap<i64, bool>> {
    let mut rows = db
        .conn
        .query(
            "SELECT p.id, a.account_type, a.display_name, a.custom_display_name
             FROM pending_receipt p
             JOIN transactions t ON t.id = p.linked_transaction_id
             JOIN accounts a ON a.id = t.account_id",
            (),
        )
        .await?;
    let mut out = std::collections::HashMap::new();
    while let Some(row) = rows.next().await? {
        let id: i64 = row.get(0)?;
        let account_type: Option<String> = row.get(1)?;
        let display_name: String = row.get(2)?;
        let custom: Option<String> = row.get(3)?;
        out.insert(
            id,
            account_is_business(account_type.as_deref(), &display_name, custom.as_deref()),
        );
    }
    Ok(out)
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

    #[test]
    fn purpose_follows_the_paying_account() {
        use PayingSide::*;
        let personal = Some(Purpose::Personal);
        let remix = Some(Purpose::RemixMix);
        let client = Some(Purpose::Cencora);
        assert_eq!(derive_claim(personal, Personal).summary, SUMMARY_NO_CLAIM);
        assert_eq!(derive_claim(personal, Business).summary, SUMMARY_NO_CLAIM);
        assert_eq!(derive_claim(personal, Unknown).summary, SUMMARY_NO_CLAIM);
        assert!(!derive_claim(personal, Personal).remixmix);
        assert_eq!(derive_claim(remix, Business).summary, SUMMARY_BUSINESS);
        assert!(!derive_claim(remix, Business).remixmix);
        let remix_personal = derive_claim(remix, Personal);
        assert!(remix_personal.remixmix && !remix_personal.cencora);
        assert_eq!(remix_personal.summary, SUMMARY_REMIX);
        let both = derive_claim(client, Personal);
        assert!(both.remixmix && both.cencora);
        assert_eq!(both.summary, SUMMARY_BOTH);
        let client_only = derive_claim(client, Business);
        assert!(!client_only.remixmix && client_only.cencora);
        assert_eq!(client_only.summary, SUMMARY_CLIENT);
        assert_eq!(derive_claim(remix, Unknown).summary, SUMMARY_WAITING);
        assert_eq!(derive_claim(client, Unknown).summary, SUMMARY_WAITING);
        assert!(!derive_claim(client, Unknown).cencora);
        assert_eq!(derive_claim(None, Personal).summary, SUMMARY_NOT_DECIDED);
    }

    #[test]
    fn business_accounts_are_tide_capital_on_tap_or_a_set_business_type() {
        assert!(account_is_business(Some("business_current"), "Smile", None));
        assert!(account_is_business(
            Some("business_credit_card"),
            "Other",
            None
        ));
        assert!(!account_is_business(Some("current"), "Tide Current Account", None));
        assert!(account_is_business(Some("TRANSACTION"), "Tide Current Account", None));
        assert!(account_is_business(None, "Capital on Tap", None));
        assert!(account_is_business(Some("TRANSACTION"), "Capital on Tap", None));
        assert!(!account_is_business(Some("TRANSACTION"), "Smile", None));
        assert!(!account_is_business(None, "Vanquis", None));
        assert_eq!(
            paying_side_of_receipt(false, None, Some("unknown"), Some("business")),
            PayingSide::Unknown
        );
        assert_eq!(
            paying_side_of_receipt(false, None, Some("cash"), None),
            PayingSide::Personal
        );
        assert_eq!(
            paying_side_of_receipt(false, None, Some("account"), Some("business")),
            PayingSide::Business
        );
        assert_eq!(
            paying_side_of_receipt(true, Some(false), Some("unknown"), None),
            PayingSide::Personal
        );
    }

    #[test]
    fn stored_ticks_map_onto_one_purpose() {
        assert_eq!(
            purpose_from_stored_flags(&parse_stored(Some("[\"Not claiming\"]"))),
            Some(PURPOSE_PERSONAL)
        );
        assert_eq!(
            purpose_from_stored_flags(&parse_stored(Some("[\"Cencora\"]"))),
            Some(PURPOSE_CENCORA)
        );
        assert_eq!(
            purpose_from_stored_flags(&parse_stored(Some("[\"RemixMix\",\"Cencora\"]"))),
            Some(PURPOSE_CENCORA)
        );
        assert_eq!(
            purpose_from_stored_flags(&parse_stored(Some("[\"Client-X\"]"))),
            Some(PURPOSE_CENCORA)
        );
        assert_eq!(
            purpose_from_stored_flags(&parse_stored(Some("[\"RemixMix\"]"))),
            Some(PURPOSE_REMIX)
        );
        assert_eq!(purpose_from_stored_flags(&[]), None);
        assert!(normalize_purpose(Some("Other")).is_err());
        assert_eq!(normalize_purpose(Some("")).unwrap(), None);
        assert_eq!(
            normalize_purpose(Some(" RemixMix ")).unwrap().as_deref(),
            Some(PURPOSE_REMIX)
        );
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
                     account_scope = 'business', extracted_supplier = 'Shop', claim_flags = ?2,
                     purpose = 'Cencora'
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
        assert_eq!(saved.purpose.as_deref(), Some(PURPOSE_CENCORA));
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
