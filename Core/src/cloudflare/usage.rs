//! What the account used of what its plan includes, from Cloudflare's GraphQL Analytics API, which the
//! `account-analytics.read` scope opens. Cloudflare tells neither what is left of an allowance nor, to an OAuth client,
//! which plan the account is on, so the person says whether they pay for Workers, and what is left is that plan's
//! allowance less this. Counts run a few minutes behind.

use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use super::Error;
use super::api::{Account, Api};

/// D1 rows across the account's databases, today and this month, and the TURN bytes Cloudflare sent this month, as
/// Realtime bills egress only. Both start over at midnight UTC, the free plan's day; a paid plan's month is taken as
/// the calendar month, near enough to its billing period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    pub rows_read_today: u64,
    pub rows_written_today: u64,
    pub rows_read_this_month: u64,
    pub rows_written_this_month: u64,
    pub turn_egress_this_month: u64,
    /// When today and this month end, in seconds since 1970.
    pub day_ends: u64,
    pub month_ends: u64,
}

const QUERY: &str = "query ($account: string!, $today: Date!, $monthStart: Date!) {
  viewer {
    accounts(filter: { accountTag: $account }) {
      today: d1AnalyticsAdaptiveGroups(limit: 1, filter: { date_geq: $today, date_leq: $today }) {
        sum { rowsRead rowsWritten }
      }
      month: d1AnalyticsAdaptiveGroups(limit: 1, filter: { date_geq: $monthStart, date_leq: $today }) {
        sum { rowsRead rowsWritten }
      }
      turn: callsTurnUsageAdaptiveGroups(limit: 1, filter: { date_geq: $monthStart, date_leq: $today }) {
        sum { egressBytes }
      }
    }
  }
}";

#[derive(Deserialize)]
struct Reply {
    viewer: Viewer,
}

#[derive(Deserialize)]
struct Viewer {
    accounts: Vec<Groups>,
}

/// Each list is empty when nothing was used, and has one group otherwise, as none is broken down.
#[derive(Deserialize)]
struct Groups {
    today: Vec<Group<Rows>>,
    month: Vec<Group<Rows>>,
    turn: Vec<Group<Egress>>,
}

#[derive(Deserialize)]
struct Group<T> {
    sum: T,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rows {
    rows_read: u64,
    rows_written: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Egress {
    egress_bytes: u64,
}

impl Usage {
    pub async fn fetch(account: &Account, api: &Api) -> Result<Usage, Error> {
        let days = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs() / DAY);
        let (year, month, day) = civil(days);
        let variables = serde_json::json!({
            "account": account.id,
            "today": format!("{year:04}-{month:02}-{day:02}"),
            "monthStart": format!("{year:04}-{month:02}-01"),
        });
        let reply: Reply = api.graphql(QUERY, variables).await?;
        let groups = reply.viewer.accounts.into_iter().next().ok_or(Error::NoAccount)?;
        Ok(Usage {
            rows_read_today: groups.today.iter().map(|group| group.sum.rows_read).sum(),
            rows_written_today: groups.today.iter().map(|group| group.sum.rows_written).sum(),
            rows_read_this_month: groups.month.iter().map(|group| group.sum.rows_read).sum(),
            rows_written_this_month: groups.month.iter().map(|group| group.sum.rows_written).sum(),
            turn_egress_this_month: groups.turn.iter().map(|group| group.sum.egress_bytes).sum(),
            day_ends: (days + 1) * DAY,
            month_ends: month_after(days) * DAY,
        })
    }
}

const DAY: u64 = 86_400;

/// The first day of the next month, counted from 1970-01-01 as `days` is.
fn month_after(days: u64) -> u64 {
    let (year, month, _) = civil(days);
    (days + 1..).find(|next| civil(*next).0 != year || civil(*next).1 != month).unwrap()
}

/// The date `days` after 1970-01-01, as (year, month, day): Howard Hinnant's `civil_from_days`.
fn civil(days: u64) -> (u64, u64, u64) {
    let shifted = days + 719_468;
    let era = shifted / 146_097;
    let day_of_era = shifted % 146_097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    (year_of_era + era * 400 + u64::from(month <= 2), month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_since_1970_are_dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(11_016), (2000, 2, 29));
        assert_eq!(civil(20_801), (2026, 12, 14));
    }

    #[test]
    fn a_month_ends_as_the_next_begins() {
        assert_eq!(civil(month_after(11_016)), (2000, 3, 1));
        assert_eq!(civil(month_after(20_801)), (2027, 1, 1));
    }

    #[test]
    fn a_reply_with_nothing_used_is_all_zeros() {
        let reply: Reply =
            serde_json::from_str(r#"{"viewer":{"accounts":[{"today":[],"month":[{"sum":{"rowsRead":5,"rowsWritten":2}}],"turn":[]}]}}"#)
                .unwrap();
        assert_eq!(reply.viewer.accounts[0].month[0].sum.rows_read, 5);
        assert!(reply.viewer.accounts[0].turn.is_empty());
    }
}
