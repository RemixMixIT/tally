//! Read-only stale-holding flag.
//!
//! Days since each item's latest snapshot date are compared with the per-class
//! threshold John confirmed on 5 Dec 2026. A Batty-fed item past that threshold
//! is feed stalled. A manual item past it is stale. Nothing here writes items,
//! snapshots, holdings, transactions, or any existing row.
//!
//! Config lives in the existing `settings` table:
//! - `stale_holding_enabled` — on/off switch. Absent means on.
//! - `stale_holding_thresholds` — optional JSON override. Absent means
//!   [`default_thresholds`].
//!
//! The class vocabulary is [`crate::finance::ITEM_CLASSES`]. The per-class type
//! list is [`crate::finance::suggested_item_types`]. The latest snapshot date is
//! [`crate::finance::latest_snapshot_as_of`].

use chrono::NaiveDate;
use serde::Serialize;

pub const SETTING_ENABLED: &str = "stale_holding_enabled";
pub const SETTING_THRESHOLDS: &str = "stale_holding_thresholds";

/// A bank feed with no successful sync for this long has stopped.
pub const BANK_FEED_STALL_SECONDS: i64 = 2 * 86_400;
/// A broker quote feed with holdings and no sync for this long has stopped.
pub const BROKER_FEED_STALL_SECONDS: i64 = 7 * 86_400;

/// Pages that show the flag, and the surfaces that show the stale count.
pub const FLAG_PAGES: &[(&str, &str)] = &[
    ("assets", "/valuations"),
    ("investments", "/investments"),
    ("retirement", "/retirement"),
    ("review", "/review"),
];

pub const COUNT_SURFACES: &[(&str, &str)] = &[("dashboard", "/"), ("net_worth", "/net-worth")];

/// The net worth count links here: the assets list, which shows each flag.
pub const STALE_LIST_ROUTE: &str = "/valuations";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Thresholds {
    pub sipp_days: i64,
    pub trading_days: i64,
    pub isa_days: i64,
    pub property_days: i64,
    pub crowdcube_days: i64,
    pub pension_days: i64,
    pub other_days: i64,
}

pub fn default_thresholds() -> Thresholds {
    Thresholds {
        sipp_days: 7,
        trading_days: 7,
        isa_days: 35,
        property_days: 190,
        crowdcube_days: 365,
        pension_days: 365,
        other_days: 90,
    }
}

/// Absent, empty, `1`, or any other value means on. `0`, `false`, `off`, and `no` mean off.
pub fn enabled_from_setting(raw: Option<&str>) -> bool {
    match raw.map(str::trim) {
        None | Some("") => true,
        Some(v)
            if v == "0"
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("off")
                || v.eq_ignore_ascii_case("no") =>
        {
            false
        }
        Some(_) => true,
    }
}

pub fn enabled_setting_value(on: bool) -> &'static str {
    if on {
        "1"
    } else {
        "0"
    }
}

/// Lenient read. A missing, invalid, or partial document keeps the code defaults
/// for every key it does not override with an integer of at least 1.
pub fn thresholds_from_json(raw: &str) -> Thresholds {
    match parse_thresholds_json(raw) {
        Ok(t) => t,
        Err(_) => default_thresholds(),
    }
}

/// Strict parse for the settings write. Rejects the document instead of writing it.
pub fn parse_thresholds_json(raw: &str) -> Result<Thresholds, String> {
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|_| "thresholds must be a JSON object".to_string())?;
    let obj = value
        .as_object()
        .ok_or_else(|| "thresholds must be a JSON object".to_string())?;
    let mut t = default_thresholds();
    for (key, slot) in [
        ("sipp_days", &mut t.sipp_days),
        ("trading_days", &mut t.trading_days),
        ("isa_days", &mut t.isa_days),
        ("property_days", &mut t.property_days),
        ("crowdcube_days", &mut t.crowdcube_days),
        ("pension_days", &mut t.pension_days),
        ("other_days", &mut t.other_days),
    ] {
        if let Some(v) = obj.get(key) {
            let n = v
                .as_i64()
                .filter(|n| (1..=3650).contains(n))
                .ok_or_else(|| format!("{key} must be a whole number of days from 1 to 3650"))?;
            *slot = n;
        }
    }
    Ok(t)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FreshnessState {
    Fresh,
    Stale,
    FeedStalled,
    Unflagged,
}

impl FreshnessState {
    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::Stale => Some("stale"),
            Self::FeedStalled => Some("feed stalled"),
            Self::Fresh | Self::Unflagged => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ItemFreshness {
    pub state: FreshnessState,
    pub label: Option<&'static str>,
    pub days_since_snapshot: Option<i64>,
    pub threshold_days: Option<i64>,
    pub latest_snapshot_date: Option<String>,
    pub reason: &'static str,
}

pub struct ItemRef<'a> {
    pub name: &'a str,
    pub class: &'a str,
    pub item_type: &'a str,
    pub is_active: bool,
    pub latest_snapshot_date: Option<&'a str>,
    /// Set when this item is itself a stopped bank or broker feed.
    /// Valuation items leave this false. A stopped Batty valuation feed is
    /// [`ItemRef::batty_fed`] plus the age check in [`classify_item`].
    pub feed_stalled: bool,
    /// Latest snapshot was written by the Batty valuation feed.
    pub batty_fed: bool,
}

/// A valuation snapshot written by the Batty feed.
///
/// `valuation_feed::upsert_feed_snapshot` stores
/// [`crate::valuation_feed::FEED_SOURCE_TYPE`] (`other`) and a
/// `source_reference` that starts with
/// [`crate::valuation_feed::FEED_SOURCE_PREFIX`] (`batty-feed`). A manual
/// snapshot, including source type `other` without that prefix, is not one.
pub fn is_batty_fed_snapshot(source_type: Option<&str>, source_reference: Option<&str>) -> bool {
    source_type == Some(crate::valuation_feed::FEED_SOURCE_TYPE)
        && source_reference.is_some_and(|reference| {
            reference.starts_with(crate::valuation_feed::FEED_SOURCE_PREFIX)
        })
}

/// Past-threshold Batty-fed valuation items use feed-stalled wording.
/// Inside the threshold, a Batty-fed item is not stalled.
pub fn valuation_feed_stalled(batty_fed: bool, days: i64, threshold: i64) -> bool {
    batty_fed && days >= threshold
}

/// Valuation item for [`classify_item`]. `feed_stalled` stays false; the Batty
/// marker is taken from the latest snapshot's source, not set by hand.
pub fn valuation_item<'a>(
    name: &'a str,
    class: &'a str,
    item_type: &'a str,
    is_active: bool,
    latest_snapshot_date: Option<&'a str>,
    source_type: Option<&str>,
    source_reference: Option<&str>,
) -> ItemRef<'a> {
    ItemRef {
        name,
        class,
        item_type,
        is_active,
        latest_snapshot_date,
        feed_stalled: false,
        batty_fed: is_batty_fed_snapshot(source_type, source_reference),
    }
}

/// Insurance and protection stay unflagged until John maps them.
pub fn is_unmapped_cover(class: &str, item_type: &str, name: &str) -> bool {
    tokens(&format!("{class} {item_type} {name}")).any(|w| w == "insurance" || w == "protection")
}

fn tokens(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_ascii_lowercase())
}

/// Days allowed since the latest snapshot. SIPP is matched before other pensions,
/// and ISA / Crowdcube / FX before the class default. Types come from
/// [`crate::finance::suggested_item_types`].
pub fn threshold_days(class: &str, item_type: &str, name: &str, thresholds: &Thresholds) -> i64 {
    let type_l = item_type.to_ascii_lowercase();
    let name_tokens: Vec<String> = tokens(name).collect();
    let type_tokens: Vec<String> = tokens(&type_l).collect();
    let has = |words: &[String], needle: &str| words.iter().any(|w| w == needle);

    if type_l == "sipp" || has(&name_tokens, "sipp") {
        return thresholds.sipp_days;
    }
    if class == "trading"
        || type_l == "trading_account"
        || has(&type_tokens, "fx")
        || has(&name_tokens, "fx")
        || name.to_ascii_lowercase().contains("global prime")
    {
        return thresholds.trading_days;
    }
    if type_l == "isa"
        || type_l == "cash_isa"
        || has(&type_tokens, "isa")
        || has(&name_tokens, "isa")
    {
        return thresholds.isa_days;
    }
    if type_l == "crowdcube" || has(&name_tokens, "crowdcube") {
        return thresholds.crowdcube_days;
    }
    if class == "property" {
        return thresholds.property_days;
    }
    if class == "pension" {
        return thresholds.pension_days;
    }
    thresholds.other_days
}

pub fn classify_item(
    item: &ItemRef<'_>,
    thresholds: &Thresholds,
    today: NaiveDate,
) -> ItemFreshness {
    if is_unmapped_cover(item.class, item.item_type, item.name) {
        return ItemFreshness {
            state: FreshnessState::Unflagged,
            label: None,
            days_since_snapshot: item.latest_snapshot_date.and_then(|d| days_since(today, d)),
            threshold_days: None,
            latest_snapshot_date: item.latest_snapshot_date.map(str::to_string),
            reason: "unmapped",
        };
    }

    let threshold = threshold_days(item.class, item.item_type, item.name, thresholds);
    let days = item.latest_snapshot_date.and_then(|d| days_since(today, d));
    let date = item.latest_snapshot_date.map(str::to_string);

    if item.feed_stalled {
        return ItemFreshness {
            state: FreshnessState::FeedStalled,
            label: FreshnessState::FeedStalled.label(),
            days_since_snapshot: days,
            threshold_days: Some(threshold),
            latest_snapshot_date: date,
            reason: "feed_stalled",
        };
    }

    if !item.is_active {
        return ItemFreshness {
            state: FreshnessState::Stale,
            label: FreshnessState::Stale.label(),
            days_since_snapshot: days,
            threshold_days: Some(threshold),
            latest_snapshot_date: date,
            reason: "inactive",
        };
    }

    let Some(days) = days else {
        return ItemFreshness {
            state: FreshnessState::Stale,
            label: FreshnessState::Stale.label(),
            days_since_snapshot: None,
            threshold_days: Some(threshold),
            latest_snapshot_date: None,
            reason: "never_valued",
        };
    };

    if days >= threshold {
        if valuation_feed_stalled(item.batty_fed, days, threshold) {
            return ItemFreshness {
                state: FreshnessState::FeedStalled,
                label: FreshnessState::FeedStalled.label(),
                days_since_snapshot: Some(days),
                threshold_days: Some(threshold),
                latest_snapshot_date: date,
                reason: "feed_stalled",
            };
        }
        ItemFreshness {
            state: FreshnessState::Stale,
            label: FreshnessState::Stale.label(),
            days_since_snapshot: Some(days),
            threshold_days: Some(threshold),
            latest_snapshot_date: date,
            reason: "past_threshold",
        }
    } else {
        ItemFreshness {
            state: FreshnessState::Fresh,
            label: None,
            days_since_snapshot: Some(days),
            threshold_days: Some(threshold),
            latest_snapshot_date: date,
            reason: "within_threshold",
        }
    }
}

fn days_since(today: NaiveDate, date: &str) -> Option<i64> {
    let parsed = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    Some((today - parsed).num_days())
}

/// Stale valuation items only. Fresh, unflagged, and feed-stalled rows are not included.
pub fn headline_count(states: impl IntoIterator<Item = FreshnessState>) -> i64 {
    states
        .into_iter()
        .filter(|s| *s == FreshnessState::Stale)
        .count() as i64
}

#[derive(Debug, Clone, Copy)]
pub struct BankFeedRef<'a> {
    pub enabled: bool,
    pub last_sync_status: Option<&'a str>,
    pub last_sync_unix: Option<i64>,
    pub consent_expires_unix: Option<i64>,
    pub as_of_unix: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct BrokerFeedRef {
    pub enabled: bool,
    pub holding_count: i64,
    pub latest_synced_unix: Option<i64>,
    pub as_of_unix: i64,
}

pub fn bank_feed_stalled(feed: &BankFeedRef<'_>) -> bool {
    if !feed.enabled {
        return true;
    }
    if feed
        .consent_expires_unix
        .is_some_and(|deadline| feed.as_of_unix >= deadline)
    {
        return true;
    }
    if matches!(feed.last_sync_status, Some("fail")) {
        return true;
    }
    if let Some(ts) = feed.last_sync_unix {
        if feed.as_of_unix.saturating_sub(ts) >= BANK_FEED_STALL_SECONDS {
            return true;
        }
    }
    false
}

pub fn broker_feed_stalled(feed: &BrokerFeedRef) -> bool {
    if !feed.enabled {
        return true;
    }
    if feed.holding_count <= 0 {
        return false;
    }
    match feed.latest_synced_unix {
        None => true,
        Some(ts) => feed.as_of_unix.saturating_sub(ts) >= BROKER_FEED_STALL_SECONDS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finance::{suggested_item_types, ITEM_CLASSES};

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, 5).unwrap()
    }

    fn item<'a>(
        class: &'a str,
        item_type: &'a str,
        name: &'a str,
        active: bool,
        date: Option<&'a str>,
    ) -> ItemRef<'a> {
        ItemRef {
            name,
            class,
            item_type,
            is_active: active,
            latest_snapshot_date: date,
            feed_stalled: false,
            batty_fed: false,
        }
    }

    fn on(class: &str, item_type: &str, name: &str, date: &str) -> ItemFreshness {
        classify_item(
            &item(class, item_type, name, true, Some(date)),
            &default_thresholds(),
            today(),
        )
    }

    #[test]
    fn switch_defaults_on_and_recognises_off() {
        assert!(enabled_from_setting(None));
        assert!(enabled_from_setting(Some("")));
        assert!(enabled_from_setting(Some("1")));
        assert!(enabled_from_setting(Some("true")));
        assert!(!enabled_from_setting(Some("0")));
        assert!(!enabled_from_setting(Some("false")));
        assert!(!enabled_from_setting(Some("off")));
        assert!(!enabled_from_setting(Some("NO")));
        assert_eq!(enabled_setting_value(true), "1");
        assert_eq!(enabled_setting_value(false), "0");
    }

    #[test]
    fn threshold_defaults_and_json_override() {
        let d = default_thresholds();
        assert_eq!(
            (d.sipp_days, d.trading_days, d.isa_days, d.property_days),
            (7, 7, 35, 190)
        );
        assert_eq!(
            (d.crowdcube_days, d.pension_days, d.other_days),
            (365, 365, 90)
        );
        assert_eq!(thresholds_from_json("not json").sipp_days, 7);
        let custom = parse_thresholds_json(r#"{"sipp_days": 3, "other_days": 10}"#).unwrap();
        assert_eq!(custom.sipp_days, 3);
        assert_eq!(custom.isa_days, 35);
        assert_eq!(custom.other_days, 10);
        assert!(parse_thresholds_json(r#"{"sipp_days": 0}"#).is_err());
        assert!(parse_thresholds_json("[]").is_err());
    }

    #[test]
    fn fresh_within_threshold() {
        let sipp = on("pension", "sipp", "SIPP", "2026-12-04");
        assert_eq!(sipp.state, FreshnessState::Fresh);
        assert_eq!(sipp.label, None);
        assert_eq!(sipp.days_since_snapshot, Some(1));
        assert_eq!(sipp.threshold_days, Some(7));
        assert_eq!(sipp.reason, "within_threshold");

        let pension = on("pension", "workplace_pension", "Workplace", "2026-09-02");
        assert_eq!(pension.state, FreshnessState::Fresh);
        assert_eq!(pension.threshold_days, Some(365));

        let property = on("property", "residential", "Home", "2026-08-28");
        assert_eq!(property.state, FreshnessState::Fresh);
        assert_eq!(property.threshold_days, Some(190));
    }

    #[test]
    fn stale_on_the_threshold_day() {
        let sipp = on("pension", "sipp", "SIPP", "2026-11-28");
        assert_eq!(sipp.days_since_snapshot, Some(7));
        assert_eq!(sipp.state, FreshnessState::Stale);
        assert_eq!(sipp.label, Some("stale"));
        assert_eq!(sipp.reason, "past_threshold");

        let day_before = on("pension", "sipp", "SIPP", "2026-11-29");
        assert_eq!(day_before.state, FreshnessState::Fresh);
    }

    #[test]
    fn never_valued_and_inactive_are_stale() {
        let never = classify_item(
            &item("mortgage", "interest_only", "Mortgage", true, None),
            &default_thresholds(),
            today(),
        );
        assert_eq!(never.state, FreshnessState::Stale);
        assert_eq!(never.label, Some("stale"));
        assert_eq!(never.reason, "never_valued");
        assert_eq!(never.days_since_snapshot, None);
        assert_eq!(never.threshold_days, Some(90));

        let inactive = classify_item(
            &item(
                "property",
                "residential",
                "Old home",
                false,
                Some("2026-12-04"),
            ),
            &default_thresholds(),
            today(),
        );
        assert_eq!(inactive.state, FreshnessState::Stale);
        assert_eq!(inactive.reason, "inactive");
        assert_eq!(inactive.label, Some("stale"));
        assert_eq!(inactive.days_since_snapshot, Some(1));
    }

    #[test]
    fn insurance_and_protection_stay_unflagged() {
        for (class, item_type, name) in [
            ("cash", "other_cash", "Home insurance"),
            ("cash", "protection", "Life cover"),
            ("insurance", "term", "Term"),
        ] {
            let row = classify_item(
                &item(class, item_type, name, false, None),
                &default_thresholds(),
                today(),
            );
            assert_eq!(row.state, FreshnessState::Unflagged, "{name}");
            assert_eq!(row.label, None, "{name}");
            assert_eq!(row.reason, "unmapped");
        }
    }

    #[test]
    fn feed_stalled_wording_is_separate_from_stale() {
        let mut row = item("trading", "trading_account", "FX", true, Some("2026-09-06"));
        assert!(!row.feed_stalled);
        row.batty_fed = true;
        let flagged = classify_item(&row, &default_thresholds(), today());
        assert_eq!(flagged.state, FreshnessState::FeedStalled);
        assert_eq!(flagged.label, Some("feed stalled"));
        assert_eq!(flagged.reason, "feed_stalled");

        let aged = on("trading", "trading_account", "FX", "2026-09-06");
        assert_eq!(aged.state, FreshnessState::Stale);
        assert_eq!(aged.label, Some("stale"));
        assert_eq!(aged.reason, "past_threshold");
        assert_ne!(aged.label, flagged.label);
    }

    #[test]
    fn batty_fed_past_threshold_is_feed_stalled_and_within_is_fresh() {
        let thresholds = default_thresholds();
        let day = today();

        let mut fx = item(
            "trading",
            "trading_account",
            "Global Prime",
            true,
            Some("2026-09-09"),
        );
        fx.batty_fed = true;
        assert!(!fx.feed_stalled);
        let fx_flag = classify_item(&fx, &thresholds, day);
        assert_eq!(fx_flag.state, FreshnessState::FeedStalled);
        assert_eq!(fx_flag.label, Some("feed stalled"));
        assert_eq!(fx_flag.threshold_days, Some(7));
        assert_eq!(fx_flag.reason, "feed_stalled");

        let mut sipp_old = item("pension", "sipp", "SIPP", true, Some("2026-11-28"));
        sipp_old.batty_fed = true;
        let sipp_old_flag = classify_item(&sipp_old, &thresholds, day);
        assert_eq!(sipp_old_flag.days_since_snapshot, Some(7));
        assert_eq!(sipp_old_flag.state, FreshnessState::FeedStalled);
        assert_eq!(sipp_old_flag.label, Some("feed stalled"));

        let mut sipp_new = item("pension", "sipp", "SIPP", true, Some("2026-12-04"));
        sipp_new.batty_fed = true;
        let sipp_new_flag = classify_item(&sipp_new, &thresholds, day);
        assert_eq!(sipp_new_flag.state, FreshnessState::Fresh);
        assert_eq!(sipp_new_flag.label, None);
        assert_eq!(sipp_new_flag.reason, "within_threshold");

        let manual = valuation_item(
            "FX",
            "trading",
            "trading_account",
            true,
            Some("2026-09-06"),
            Some("manual_estimate"),
            None,
        );
        assert!(!manual.batty_fed);
        assert!(!manual.feed_stalled);
        let manual_flag = classify_item(&manual, &thresholds, day);
        assert_eq!(manual_flag.state, FreshnessState::Stale);
        assert_eq!(manual_flag.label, Some("stale"));

        let from_feed = valuation_item(
            "FX",
            "trading",
            "trading_account",
            true,
            Some("2026-09-06"),
            Some(crate::valuation_feed::FEED_SOURCE_TYPE),
            Some(crate::valuation_feed::FEED_SOURCE_PREFIX),
        );
        assert!(from_feed.batty_fed);
        assert!(!from_feed.feed_stalled);
        let from_feed_flag = classify_item(&from_feed, &thresholds, day);
        assert_eq!(from_feed_flag.state, FreshnessState::FeedStalled);

        let mut inactive = item(
            "trading",
            "trading_account",
            "FX",
            false,
            Some("2026-09-06"),
        );
        inactive.batty_fed = true;
        let inactive_flag = classify_item(&inactive, &thresholds, day);
        assert_eq!(inactive_flag.state, FreshnessState::Stale);
        assert_eq!(inactive_flag.reason, "inactive");

        assert!(is_batty_fed_snapshot(
            Some(crate::valuation_feed::FEED_SOURCE_TYPE),
            Some(crate::valuation_feed::FEED_SOURCE_PREFIX),
        ));
        assert!(is_batty_fed_snapshot(
            Some("other"),
            Some("batty-feed:cash")
        ));
        assert!(!is_batty_fed_snapshot(
            Some("manual_estimate"),
            Some("batty-feed")
        ));
        assert!(!is_batty_fed_snapshot(Some("other"), None));
        assert!(!is_batty_fed_snapshot(Some("other"), Some("portal")));
        assert_eq!(crate::valuation_feed::FEED_SOURCE_TYPE, "other");
        assert_eq!(crate::valuation_feed::FEED_SOURCE_PREFIX, "batty-feed");
    }

    #[test]
    fn feed_backed_and_manual_classes() {
        let t = default_thresholds();
        assert_eq!(threshold_days("pension", "sipp", "SIPP", &t), 7);
        assert_eq!(
            threshold_days("pension", "workplace_pension", "SIPP pot", &t),
            7
        );
        assert_eq!(
            threshold_days("pension", "workplace_pension", "NEST", &t),
            365
        );
        assert_eq!(
            threshold_days("pension", "frozen_pension", "Frozen", &t),
            365
        );
        assert_eq!(threshold_days("trading", "trading_account", "Book", &t), 7);
        assert_eq!(threshold_days("cash", "fx_account", "FX cash", &t), 7);
        assert_eq!(threshold_days("trading", "gia", "Global Prime", &t), 7);
        assert_eq!(threshold_days("investment", "isa", "ISA", &t), 35);
        assert_eq!(threshold_days("cash", "cash_isa", "Cash ISA", &t), 35);
        assert_eq!(
            threshold_days("investment", "crowdcube", "Unlisted", &t),
            365
        );
        assert_eq!(threshold_days("property", "residential", "Home", &t), 190);
        assert_eq!(
            threshold_days("cash", "nsi_premium_bonds", "Premium Bonds", &t),
            90
        );
        assert_eq!(
            threshold_days("mortgage", "interest_only", "Mortgage", &t),
            90
        );
        assert_eq!(threshold_days("tax_liability", "vat", "VAT", &t), 90);
        assert_eq!(threshold_days("investment", "gia", "GIA", &t), 90);
        assert_eq!(threshold_days("receivable", "invoice", "Invoice", &t), 90);
    }

    #[test]
    fn every_suggested_type_belongs_to_the_class_list() {
        for class in ITEM_CLASSES {
            let types = suggested_item_types(class);
            assert!(!types.is_empty(), "{class}");
            for item_type in types {
                let threshold = threshold_days(class, item_type, "Example", &default_thresholds());
                assert!(threshold >= 1, "{class}/{item_type}");
            }
        }
        assert!(suggested_item_types("nope").is_empty());
    }

    #[test]
    fn bank_and_broker_feeds() {
        let now = 1_700_000_000;
        assert!(!bank_feed_stalled(&BankFeedRef {
            enabled: true,
            last_sync_status: Some("success"),
            last_sync_unix: Some(now - 3_600),
            consent_expires_unix: None,
            as_of_unix: now,
        }));
        assert!(!bank_feed_stalled(&BankFeedRef {
            enabled: true,
            last_sync_status: None,
            last_sync_unix: None,
            consent_expires_unix: None,
            as_of_unix: now,
        }));
        assert!(bank_feed_stalled(&BankFeedRef {
            enabled: false,
            last_sync_status: Some("success"),
            last_sync_unix: Some(now),
            consent_expires_unix: None,
            as_of_unix: now,
        }));
        assert!(bank_feed_stalled(&BankFeedRef {
            enabled: true,
            last_sync_status: Some("fail"),
            last_sync_unix: Some(now),
            consent_expires_unix: None,
            as_of_unix: now,
        }));
        assert!(bank_feed_stalled(&BankFeedRef {
            enabled: true,
            last_sync_status: Some("success"),
            last_sync_unix: Some(now - BANK_FEED_STALL_SECONDS),
            consent_expires_unix: None,
            as_of_unix: now,
        }));
        assert!(bank_feed_stalled(&BankFeedRef {
            enabled: true,
            last_sync_status: Some("success"),
            last_sync_unix: Some(now),
            consent_expires_unix: Some(now),
            as_of_unix: now,
        }));

        assert!(!broker_feed_stalled(&BrokerFeedRef {
            enabled: true,
            holding_count: 0,
            latest_synced_unix: None,
            as_of_unix: now,
        }));
        assert!(broker_feed_stalled(&BrokerFeedRef {
            enabled: false,
            holding_count: 0,
            latest_synced_unix: None,
            as_of_unix: now,
        }));
        assert!(broker_feed_stalled(&BrokerFeedRef {
            enabled: true,
            holding_count: 2,
            latest_synced_unix: None,
            as_of_unix: now,
        }));
        assert!(!broker_feed_stalled(&BrokerFeedRef {
            enabled: true,
            holding_count: 2,
            latest_synced_unix: Some(now - 3_600),
            as_of_unix: now,
        }));
        assert!(broker_feed_stalled(&BrokerFeedRef {
            enabled: true,
            holding_count: 1,
            latest_synced_unix: Some(now - BROKER_FEED_STALL_SECONDS),
            as_of_unix: now,
        }));
    }

    #[test]
    fn headline_count_is_stale_only_and_pages_are_fixed() {
        let states = [
            FreshnessState::Fresh,
            FreshnessState::Stale,
            FreshnessState::Stale,
            FreshnessState::FeedStalled,
            FreshnessState::Unflagged,
        ];
        assert_eq!(headline_count(states), 2);
        assert_eq!(FLAG_PAGES.len(), 4);
        assert_eq!(
            FLAG_PAGES,
            &[
                ("assets", "/valuations"),
                ("investments", "/investments"),
                ("retirement", "/retirement"),
                ("review", "/review"),
            ]
        );
        assert_eq!(
            COUNT_SURFACES,
            &[("dashboard", "/"), ("net_worth", "/net-worth")]
        );
        assert_eq!(STALE_LIST_ROUTE, "/valuations");
    }
}
