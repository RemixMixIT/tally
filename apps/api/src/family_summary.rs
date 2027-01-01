//! Read-only family summary totals for John's personal books and RemixMix Limited.
//!
//! Totals only: no account numbers, sort codes, or transaction lines. VAT and
//! Corporation Tax reserves are always reported as not available, never as zero,
//! and nothing is derived from `tax_liability_details`.

use crate::finance::{self, FinanceWorld};
use serde::Serialize;

const BUSINESS_ACCOUNT_NAMES: &[&str] = &["tide current", "tide instant saver", "capital on tap"];

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ReserveFigure {
    pub available: bool,
    pub status: &'static str,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct BookTotals {
    pub assets_gbp: f64,
    pub liabilities_gbp: f64,
    pub net_worth_gbp: f64,
    pub vat_reserve: ReserveFigure,
    pub corporation_tax_reserve: ReserveFigure,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct FamilySummary {
    pub source: &'static str,
    pub as_of: String,
    pub john_personal: BookTotals,
    pub remixmix_limited: BookTotals,
}

fn withheld_reserve() -> ReserveFigure {
    ReserveFigure {
        available: false,
        status: "not_available",
    }
}

fn book_totals(world: &FinanceWorld) -> BookTotals {
    let report = finance::compute_net_worth(world, None);
    BookTotals {
        assets_gbp: report.assets_gbp,
        liabilities_gbp: report.liabilities_gbp,
        net_worth_gbp: report.net_worth_gbp,
        vat_reserve: withheld_reserve(),
        corporation_tax_reserve: withheld_reserve(),
    }
}

pub fn is_business_account(name: &str, account_type: Option<&str>) -> bool {
    let t = account_type.unwrap_or("");
    if t.starts_with("business_") {
        return true;
    }
    let n = name.to_ascii_lowercase();
    BUSINESS_ACCOUNT_NAMES.iter().any(|needle| n.contains(needle))
}

pub fn is_limited_owner(owner_entity: &str) -> bool {
    matches!(
        owner_entity.trim().to_ascii_lowercase().as_str(),
        "limited_company" | "remixmix" | "remixmix limited" | "company"
    )
}

fn split_world(world: &FinanceWorld, limited: bool) -> FinanceWorld {
    let items: Vec<_> = world
        .items
        .iter()
        .filter(|item| is_limited_owner(&item.owner_entity) == limited)
        .cloned()
        .collect();
    let item_ids: std::collections::HashSet<i64> = items.iter().map(|i| i.id).collect();
    FinanceWorld {
        items,
        snapshots: world
            .snapshots
            .iter()
            .filter(|s| item_ids.contains(&s.financial_item_id))
            .cloned()
            .collect(),
        holdings: world
            .holdings
            .iter()
            .filter(|h| item_ids.contains(&h.financial_item_id))
            .cloned()
            .collect(),
        mortgages: world
            .mortgages
            .iter()
            .filter(|m| item_ids.contains(&m.financial_item_id))
            .cloned()
            .collect(),
        accounts: world
            .accounts
            .iter()
            .filter(|a| is_business_account(&a.name, a.account_type.as_deref()) == limited)
            .cloned()
            .collect(),
        // Broker/Yahoo holdings have no owner_entity on this route; they stay on John's personal books.
        broker_holdings_gbp: if limited {
            0.0
        } else {
            world.broker_holdings_gbp
        },
    }
}

pub fn summarise(world: &FinanceWorld, as_of: String) -> FamilySummary {
    FamilySummary {
        source: "Tally",
        as_of,
        john_personal: book_totals(&split_world(world, false)),
        remixmix_limited: book_totals(&split_world(world, true)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finance::{AccountBalanceView, ItemView, SnapshotView};

    fn account(name: &str, account_type: &str, cents: i64) -> AccountBalanceView {
        AccountBalanceView {
            id: 1,
            name: name.into(),
            kind: "account".into(),
            account_type: Some(account_type.into()),
            balance_cents: Some(cents),
            currency: "GBP".into(),
        }
    }

    fn item(id: i64, owner: &str) -> ItemView {
        ItemView {
            id,
            name: format!("item-{id}"),
            class: "investment".into(),
            item_type: "gia".into(),
            owner_entity: owner.into(),
            parent_item_id: None,
            currency: "GBP".into(),
            is_asset: 1,
            is_liability: 0,
            is_rollup: 0,
            is_active: 1,
        }
    }

    fn snap(item_id: i64, gbp: f64) -> SnapshotView {
        SnapshotView {
            id: item_id,
            financial_item_id: item_id,
            valuation_date: "2027-01-01".into(),
            native_value: gbp,
            currency: "GBP".into(),
            gbp_value: gbp,
            confidence: "confirmed".into(),
            source_type: "manual_estimate".into(),
        }
    }

    #[test]
    fn splits_personal_and_limited_totals() {
        let world = FinanceWorld {
            items: vec![item(1, "personal"), item(2, "limited_company")],
            snapshots: vec![snap(1, 100.0), snap(2, 250.0)],
            holdings: vec![],
            mortgages: vec![],
            accounts: vec![
                account("TSB Main Account", "current", 10_000),
                account("Tide Current", "business_current", 40_000),
            ],
            broker_holdings_gbp: 0.0,
        };
        let summary = summarise(&world, "2027-01-01T00:00:00Z".into());
        assert_eq!(summary.source, "Tally");
        assert!((summary.john_personal.assets_gbp - 200.0).abs() < 1e-9);
        assert!((summary.remixmix_limited.assets_gbp - 650.0).abs() < 1e-9);
        assert!(!summary.john_personal.vat_reserve.available);
        assert_eq!(summary.john_personal.vat_reserve.status, "not_available");
        assert!(!summary.remixmix_limited.corporation_tax_reserve.available);
        assert_eq!(
            summary.remixmix_limited.corporation_tax_reserve.status,
            "not_available"
        );
    }

    #[test]
    fn reserves_are_never_zero() {
        let world = FinanceWorld::default();
        let summary = summarise(&world, "2027-01-01T00:00:00Z".into());
        let json = serde_json::to_value(&summary).unwrap();
        assert_eq!(json["john_personal"]["vat_reserve"]["available"], false);
        assert_eq!(
            json["john_personal"]["vat_reserve"]["status"],
            "not_available"
        );
        assert!(json["john_personal"]["vat_reserve"].get("gbp").is_none());
        assert_ne!(json["john_personal"]["vat_reserve"]["status"], 0);
    }
}
