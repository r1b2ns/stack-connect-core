//! Google Analytics reports of a Firebase project (Analytics Data API): the
//! dashboard, and the smaller sets the home cards draw.
//!
//! The property comes from the project's own link, so hosts only know the
//! project id.

use std::collections::HashMap;
use std::sync::Arc;

use reqwest::Method;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};

use super::projects::{analytics_property, AnalyticsPropertyInfo};
use crate::audit::AuditBinding;
use crate::auth::token::unix_now;
use crate::logging::{self, target};
use crate::providers::google::client::GoogleClient;
use crate::providers::google::error::GoogleApiError;
use crate::providers::google::service::GoogleService;
use crate::providers::googleplay::timestamp::unix_seconds_to_iso8601;

const API_VERSION: &str = "v1beta";
/// Days the dashboard covers (the Firebase console's default).
const DASHBOARD_DAYS: u32 = 30;
/// Rows of each ranked list.
const TOP_LIMIT: usize = 10;
const COHORT_WEEKS: usize = 6;
/// Minutes the realtime report covers.
const REALTIME_MINUTES: usize = 30;
const DEFAULT_CURRENCY: &str = "USD";
/// Days of each window of the version stability report.
const STABILITY_DAYS: u32 = 7;
/// Versions and platforms read at most.
const STABILITY_ROWS: usize = 100;
const CURRENT_RANGE: &str = "current";
const PREVIOUS_RANGE: &str = "previous";
/// What Analytics calls the second range when it drops its name.
const UNNAMED_PREVIOUS_RANGE: &str = "date_range_1";
const SECONDS_PER_DAY: i64 = 86_400;

/// The Analytics dashboard of a Firebase project over the last 30 days. A
/// section whose report failed is empty.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct AnalyticsDashboardInfo {
    pub property: AnalyticsPropertyInfo,
    pub active_users: AnalyticsActiveUsersInfo,
    /// `None` when the period has no data at all.
    pub key_metrics: Option<AnalyticsKeyMetricsInfo>,
    /// The ranked lists have at most ten items, highest first.
    pub top_events: Vec<AnalyticsRankedInfo>,
    pub key_events: Vec<AnalyticsRankedInfo>,
    pub countries: Vec<AnalyticsRankedInfo>,
    pub platforms: Vec<AnalyticsRankedInfo>,
    pub app_versions: Vec<AnalyticsRankedInfo>,
    /// New users by "source / medium".
    pub acquisition: Vec<AnalyticsRankedInfo>,
    /// Share of users without a crash, 0 to 1.
    pub crash_free_users_rate: Option<f64>,
    /// The last six complete weeks, oldest first; weeks without new users are
    /// left out.
    pub retention: Vec<AnalyticsCohortInfo>,
    pub realtime: Option<AnalyticsRealtimeInfo>,
}

/// Active users per day.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AnalyticsActiveUsersInfo {
    /// Oldest first.
    pub days: Vec<AnalyticsActiveUsersDay>,
    /// The latest day; `None` without data.
    pub latest: Option<AnalyticsActiveUsersDay>,
}

/// The users active in the 1, 7 and 28 days up to a day.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AnalyticsActiveUsersDay {
    /// `yyyy-MM-dd`, in the property's time zone.
    pub date: String,
    pub daily: i64,
    pub weekly: i64,
    pub monthly: i64,
}

/// The dashboard's headline numbers.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct AnalyticsKeyMetricsInfo {
    pub new_users: i64,
    /// Seconds per active user; `None` without active users.
    pub average_engagement_seconds: Option<f64>,
    pub total_revenue: f64,
    /// ISO 4217, `USD` when Google does not say.
    pub currency_code: String,
}

/// An item of a ranked list.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AnalyticsRankedInfo {
    pub name: String,
    pub value: i64,
}

/// The users who first came in one week, and how many came back.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct AnalyticsCohortInfo {
    /// Its first day, a Sunday: `yyyy-MM-dd`.
    pub week_start: String,
    pub users: i64,
    /// Index n: the share of `users` active n weeks later (0 to 1), `None`
    /// for a week that has not started.
    pub retention: Vec<Option<f64>>,
}

/// The users of the last 30 minutes.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AnalyticsRealtimeInfo {
    pub total_users: i64,
    /// 30 values; index n is n minutes ago.
    pub users_per_minute: Vec<i64>,
}

/// What the home cards draw. A part whose report failed is `None`.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct AnalyticsSummaryInfo {
    pub active_users: AnalyticsActiveUsersInfo,
    pub realtime: Option<AnalyticsRealtimeInfo>,
    /// Over the last 30 days, 0 to 1.
    pub crash_free_users_rate: Option<f64>,
    /// Only when asked for.
    pub version_stability: Option<AnalyticsVersionStabilityInfo>,
}

/// Crash-free users per app version over the last 7 days and the 7 before,
/// to tell a version that crashes more than the previous one.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct AnalyticsVersionStabilityInfo {
    /// Today included.
    pub current: Vec<AnalyticsVersionStabilityRow>,
    pub previous: Vec<AnalyticsVersionStabilityRow>,
}

/// One app version on one platform over a window.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct AnalyticsVersionStabilityRow {
    pub app_version: String,
    /// `iOS`, `Android` or `web`.
    pub platform: String,
    pub active_users: i64,
    /// 0 to 1; `None` when Google gave none.
    pub crash_free_rate: Option<f64>,
}

/// Reads the Google Analytics reports of a Firebase project. Reached via
/// [`crate::FirebaseProvider::analytics`]. Needs the `analytics.readonly`
/// scope.
#[derive(uniffi::Object)]
pub struct GoogleAnalyticsReports {
    client: Arc<GoogleClient>,
    audit: AuditBinding,
    /// Unix seconds; which weeks are complete depends on today.
    now: fn() -> i64,
}

impl GoogleAnalyticsReports {
    pub(crate) fn new(client: Arc<GoogleClient>, audit: AuditBinding) -> Arc<Self> {
        Self::with_clock(client, audit, unix_now)
    }

    fn with_clock(client: Arc<GoogleClient>, audit: AuditBinding, now: fn() -> i64) -> Arc<Self> {
        Arc::new(Self { client, audit, now })
    }

    async fn linked_property(
        &self,
        project_id: &str,
    ) -> Result<AnalyticsPropertyInfo, GoogleApiError> {
        analytics_property(&self.client, project_id)
            .await?
            .ok_or(GoogleApiError::NoAnalyticsProperty)
    }

    /// `POST properties/{id}:{method}`.
    async fn run<T: DeserializeOwned>(
        &self,
        property: &AnalyticsPropertyInfo,
        method: &str,
        body: Value,
    ) -> Result<T, GoogleApiError> {
        let resource = format!("{}:{method}", property.property_id);
        let request = self
            .client
            .request(
                GoogleService::AnalyticsData,
                Method::POST,
                &[API_VERSION, "properties", &resource],
            )?
            .json(body);
        self.client.fetch(&request).await
    }

    async fn active_users(
        &self,
        property: &AnalyticsPropertyInfo,
        days: u32,
    ) -> Result<AnalyticsActiveUsersInfo, GoogleApiError> {
        let report: Report = self
            .run(property, "runReport", active_users_request(days))
            .await?;
        Ok(active_users(&report))
    }

    async fn realtime(&self, property: &AnalyticsPropertyInfo) -> Option<AnalyticsRealtimeInfo> {
        let body = json!({
            "dimensions": names(&["minutesAgo"]),
            "metrics": names(&["activeUsers"]),
            "metricAggregations": ["TOTAL"],
        });
        optional("realtime", self.run(property, "runRealtimeReport", body))
            .await
            .map(|report: Report| realtime(&report))
    }

    async fn crash_free_users(&self, property: &AnalyticsPropertyInfo) -> Option<f64> {
        let report: Report = optional(
            "crash-free users",
            self.run(property, "runReport", crash_free_request()),
        )
        .await?;
        report.total("crashFreeUsersRate")
    }

    async fn version_stability(
        &self,
        property: &AnalyticsPropertyInfo,
    ) -> Option<AnalyticsVersionStabilityInfo> {
        let report: Report = optional(
            "crash-free users by version",
            self.run(property, "runReport", stability_request()),
        )
        .await?;
        Some(version_stability(&report))
    }

    async fn retention(
        &self,
        property: &AnalyticsPropertyInfo,
        today: i64,
    ) -> Vec<AnalyticsCohortInfo> {
        let weeks = cohort_weeks(today);
        let report: Option<Report> = optional(
            "retention",
            self.run(property, "runReport", cohort_request(&weeks)),
        )
        .await;
        report.map_or_else(Vec::new, |report| retention(&report, &weeks, today))
    }

    /// Several reports in one request. They fail together.
    async fn batch(
        &self,
        property: &AnalyticsPropertyInfo,
        what: &str,
        requests: Vec<Value>,
    ) -> Vec<Report> {
        let body = json!({ "requests": requests });
        let batch: Option<BatchDto> =
            optional(what, self.run(property, "batchRunReports", body)).await;
        batch.unwrap_or_default().reports
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl GoogleAnalyticsReports {
    /// The whole dashboard, its reports read at the same time.
    ///
    /// # Errors
    /// [`GoogleApiError::NoAnalyticsProperty`] when the project is linked to
    /// none, and whatever the "active users" report fails with (`Refused` /
    /// `ScopeInsufficient` when the Google sign-in lacks the Analytics
    /// scope). Any other report that fails leaves its sections empty.
    pub async fn fetch_dashboard(
        &self,
        project_id: String,
    ) -> Result<AnalyticsDashboardInfo, GoogleApiError> {
        self.audit
            .run("google_analytics.fetch_dashboard", async {
                let property = self.linked_property(&project_id).await?;
                let today = (self.now)().div_euclid(SECONDS_PER_DAY);
                let audience = vec![
                    report_request(&[], &KEY_METRICS),
                    ranked_request(&["eventName"], "eventCount"),
                    ranked_request(&["eventName"], "keyEvents"),
                    ranked_request(&["country"], "activeUsers"),
                    ranked_request(&["platform"], "activeUsers"),
                ];
                let versions = vec![
                    ranked_request(&["appVersion"], "activeUsers"),
                    ranked_request(&["firstUserSource", "firstUserMedium"], "newUsers"),
                    crash_free_request(),
                ];
                let (active_users, audience, versions, retention, realtime) = tokio::join!(
                    self.active_users(&property, DASHBOARD_DAYS),
                    self.batch(&property, "key metrics and top lists", audience),
                    self.batch(&property, "versions and acquisition", versions),
                    self.retention(&property, today),
                    self.realtime(&property),
                );
                let list = |reports: &[Report], index: usize| {
                    reports.get(index).map_or_else(Vec::new, ranked)
                };
                let mut key_events = list(&audience, 2);
                key_events.retain(|event| event.value > 0);
                Ok(AnalyticsDashboardInfo {
                    active_users: active_users?,
                    key_metrics: audience.first().and_then(key_metrics),
                    top_events: list(&audience, 1),
                    key_events,
                    countries: list(&audience, 3),
                    platforms: list(&audience, 4),
                    app_versions: list(&versions, 0),
                    acquisition: list(&versions, 1),
                    crash_free_users_rate: versions
                        .get(2)
                        .and_then(|report| report.total("crashFreeUsersRate")),
                    retention,
                    realtime,
                    property,
                })
            })
            .await
    }

    /// The few numbers the home cards draw. `include_version_stability` adds
    /// the crash-free users per version, a heavier report the host should ask
    /// for less often.
    ///
    /// # Errors
    /// As [`Self::fetch_dashboard`]; a part that fails is `None`.
    pub async fn fetch_summary(
        &self,
        project_id: String,
        include_version_stability: bool,
    ) -> Result<AnalyticsSummaryInfo, GoogleApiError> {
        self.audit
            .run("google_analytics.fetch_summary", async {
                let property = self.linked_property(&project_id).await?;
                let stability = async {
                    if include_version_stability {
                        self.version_stability(&property).await
                    } else {
                        None
                    }
                };
                let (active_users, realtime, crash_free_users_rate, version_stability) = tokio::join!(
                    self.active_users(&property, DASHBOARD_DAYS),
                    self.realtime(&property),
                    self.crash_free_users(&property),
                    stability,
                );
                Ok(AnalyticsSummaryInfo {
                    active_users: active_users?,
                    realtime,
                    crash_free_users_rate,
                    version_stability,
                })
            })
            .await
    }

    /// Active users of the last `days` days, today included.
    ///
    /// # Errors
    /// As [`Self::fetch_dashboard`].
    pub async fn fetch_active_users(
        &self,
        project_id: String,
        days: u32,
    ) -> Result<AnalyticsActiveUsersInfo, GoogleApiError> {
        self.audit
            .run("google_analytics.fetch_active_users", async {
                let property = self.linked_property(&project_id).await?;
                self.active_users(&property, days).await
            })
            .await
    }
}

/// `report`, or `None` (logged) when it fails.
async fn optional<T>(
    what: &str,
    report: impl std::future::Future<Output = Result<T, GoogleApiError>>,
) -> Option<T> {
    match report.await {
        Ok(report) => Some(report),
        Err(err) => {
            logging::warn(target::FIREBASE, || {
                format!("Analytics: the {what} report failed and is left out: {err}")
            });
            None
        }
    }
}

// ---- requests --------------------------------------------------------------

/// In the order the headline numbers are asked for.
const KEY_METRICS: [&str; 4] = [
    "newUsers",
    "userEngagementDuration",
    "activeUsers",
    "totalRevenue",
];

/// `[{"name": …}, …]`, how dimensions and metrics are asked for.
fn names(names: &[&str]) -> Value {
    names.iter().map(|name| json!({ "name": name })).collect()
}

/// A report over the dashboard's period.
fn report_request(dimensions: &[&str], metrics: &[&str]) -> Value {
    let mut request = json!({
        "metrics": names(metrics),
        "dateRanges": [{ "startDate": format!("{DASHBOARD_DAYS}daysAgo"), "endDate": "today" }],
    });
    if !dimensions.is_empty() {
        request["dimensions"] = names(dimensions);
    }
    request
}

fn crash_free_request() -> Value {
    report_request(&[], &["crashFreeUsersRate"])
}

/// The top rows of `dimensions` by `metric`.
fn ranked_request(dimensions: &[&str], metric: &str) -> Value {
    let mut request = report_request(dimensions, &[metric]);
    request["orderBys"] = json!([{ "metric": { "metricName": metric }, "desc": true }]);
    request["limit"] = TOP_LIMIT.into();
    request
}

fn active_users_request(days: u32) -> Value {
    json!({
        "dimensions": names(&["date"]),
        "metrics": names(&["activeUsers", "active7DayUsers", "active28DayUsers"]),
        "dateRanges": [{ "startDate": format!("{days}daysAgo"), "endDate": "today" }],
        "orderBys": [{ "dimension": { "dimensionName": "date" }, "desc": false }],
        "keepEmptyRows": true,
    })
}

fn stability_request() -> Value {
    let days_ago = |days: u32| format!("{days}daysAgo");
    json!({
        "dimensions": names(&["appVersion", "platform"]),
        "metrics": names(&["activeUsers", "crashFreeUsersRate"]),
        "dateRanges": [
            { "startDate": days_ago(STABILITY_DAYS - 1), "endDate": "today", "name": CURRENT_RANGE },
            { "startDate": days_ago(2 * STABILITY_DAYS - 1), "endDate": days_ago(STABILITY_DAYS),
              "name": PREVIOUS_RANGE },
        ],
        "orderBys": [{ "metric": { "metricName": "activeUsers" }, "desc": true }],
        "limit": STABILITY_ROWS,
    })
}

/// A cohort report has no date ranges of its own: each cohort carries one.
fn cohort_request(weeks: &[i64]) -> Value {
    let cohorts: Vec<Value> = weeks
        .iter()
        .enumerate()
        .map(|(index, start)| {
            json!({
                "name": cohort_name(index),
                "dimension": "firstSessionDate",
                "dateRange": { "startDate": day(*start), "endDate": day(start + 6) },
            })
        })
        .collect();
    json!({
        "dimensions": names(&["cohort", "cohortNthWeek"]),
        "metrics": names(&["cohortActiveUsers"]),
        "cohortSpec": {
            "cohorts": cohorts,
            "cohortsRange": {
                "granularity": "WEEKLY",
                "startOffset": 0,
                "endOffset": weeks.len().saturating_sub(1),
            },
            "cohortReportSettings": { "accumulate": false },
        },
    })
}

fn cohort_name(index: usize) -> String {
    format!("cohort_{index}")
}

/// The Sundays (days since the epoch, UTC) that start the last complete
/// Sunday-to-Saturday weeks before `today`, oldest first.
fn cohort_weeks(today: i64) -> Vec<i64> {
    // 1970-01-01 was a Thursday; Sunday is 0.
    let weekday = (today + 4).rem_euclid(7);
    // On a Saturday that week is not complete yet.
    let last_saturday = today - weekday - 1;
    let last_sunday = last_saturday - 6;
    (0..COHORT_WEEKS)
        .rev()
        .filter_map(|back| i64::try_from(back).ok())
        .map(|back| last_sunday - 7 * back)
        .collect()
}

/// `yyyy-MM-dd` of a day since the epoch.
fn day(days: i64) -> String {
    days.checked_mul(SECONDS_PER_DAY)
        .and_then(unix_seconds_to_iso8601)
        .and_then(|date| date.get(..10).map(str::to_string))
        .unwrap_or_default()
}

// ---- answers ---------------------------------------------------------------

#[derive(Deserialize, Default)]
struct BatchDto {
    #[serde(default)]
    reports: Vec<Report>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    #[serde(default)]
    dimension_headers: Vec<HeaderDto>,
    #[serde(default)]
    metric_headers: Vec<HeaderDto>,
    #[serde(default)]
    rows: Vec<Row>,
    #[serde(default)]
    totals: Vec<Row>,
    metadata: Option<MetadataDto>,
}

#[derive(Deserialize)]
struct HeaderDto {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    #[serde(default)]
    dimension_values: Vec<ValueDto>,
    #[serde(default)]
    metric_values: Vec<ValueDto>,
}

#[derive(Deserialize)]
struct ValueDto {
    value: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MetadataDto {
    currency_code: Option<String>,
}

impl Row {
    fn dimension(&self, index: usize) -> Option<&str> {
        self.dimension_values.get(index)?.value.as_deref()
    }

    fn metric(&self, index: usize) -> Option<&str> {
        self.metric_values.get(index)?.value.as_deref()
    }

    /// A whole number, 0 when absent. They come as text, sometimes decimal
    /// (`12.0`).
    fn count(&self, index: usize) -> i64 {
        self.metric(index).map_or(0, whole)
    }
}

impl Report {
    fn dimension_index(&self, name: &str) -> Option<usize> {
        self.dimension_headers.iter().position(|h| h.name == name)
    }

    fn metric_index(&self, name: &str) -> Option<usize> {
        self.metric_headers.iter().position(|h| h.name == name)
    }

    /// The value of `metric` in a report without dimensions.
    fn total(&self, metric: &str) -> Option<f64> {
        let index = self
            .metric_index(metric)
            .or_else(|| KEY_METRICS.iter().position(|known| *known == metric))
            .unwrap_or(0);
        number(self.rows.first()?.metric(index)?)
    }
}

fn number(text: &str) -> Option<f64> {
    text.trim()
        .parse()
        .ok()
        .filter(|number: &f64| number.is_finite())
}

/// `text` as a whole number, decimals dropped.
fn whole(text: &str) -> i64 {
    text.trim()
        .parse()
        // `as` saturates and `number` is finite.
        .unwrap_or_else(|_| number(text).unwrap_or(0.0) as i64)
}

fn active_users(report: &Report) -> AnalyticsActiveUsersInfo {
    let mut days: Vec<AnalyticsActiveUsersDay> = report
        .rows
        .iter()
        .filter_map(|row| {
            Some(AnalyticsActiveUsersDay {
                date: report_day(row.dimension(0)?)?,
                daily: row.count(0),
                weekly: row.count(1),
                monthly: row.count(2),
            })
        })
        .collect();
    days.sort_by(|a, b| a.date.cmp(&b.date));
    AnalyticsActiveUsersInfo {
        latest: days.last().cloned(),
        days,
    }
}

/// `yyyyMMdd` as `yyyy-MM-dd`; `None` for anything else (`(other)`).
fn report_day(text: &str) -> Option<String> {
    let is_day = text.len() == 8 && text.bytes().all(|b| b.is_ascii_digit());
    is_day
        .then(|| {
            Some(format!(
                "{}-{}-{}",
                text.get(..4)?,
                text.get(4..6)?,
                text.get(6..)?
            ))
        })
        .flatten()
}

fn key_metrics(report: &Report) -> Option<AnalyticsKeyMetricsInfo> {
    let row = report.rows.first()?;
    let total = |metric| report.total(metric).unwrap_or(0.0);
    let active_users = total("activeUsers");
    let new_users = report.metric_index("newUsers").unwrap_or(0);
    Some(AnalyticsKeyMetricsInfo {
        new_users: row.count(new_users),
        average_engagement_seconds: (active_users > 0.0)
            .then(|| total("userEngagementDuration") / active_users),
        total_revenue: total("totalRevenue"),
        currency_code: report
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.currency_code.clone())
            .filter(|code| !code.is_empty())
            .unwrap_or_else(|| DEFAULT_CURRENCY.to_string()),
    })
}

/// One item per row, its dimensions joined with " / ", highest first.
fn ranked(report: &Report) -> Vec<AnalyticsRankedInfo> {
    let mut items: Vec<AnalyticsRankedInfo> = report
        .rows
        .iter()
        .filter_map(|row| {
            let names: Vec<&str> = row
                .dimension_values
                .iter()
                .filter_map(|value| value.value.as_deref())
                .collect();
            (!names.is_empty()).then(|| AnalyticsRankedInfo {
                name: names.join(" / "),
                value: row.count(0),
            })
        })
        .collect();
    items.sort_by_key(|item| std::cmp::Reverse(item.value));
    items.truncate(TOP_LIMIT);
    items
}

fn realtime(report: &Report) -> AnalyticsRealtimeInfo {
    let mut users_per_minute = vec![0; REALTIME_MINUTES];
    for row in &report.rows {
        let minute = row
            .dimension(0)
            .and_then(|minute| minute.parse::<usize>().ok());
        if let Some(slot) = minute.and_then(|minute| users_per_minute.get_mut(minute)) {
            *slot = row.count(0);
        }
    }
    AnalyticsRealtimeInfo {
        // Without a total, at least the busiest minute's users were there.
        total_users: report
            .totals
            .first()
            .and_then(|row| row.metric(0))
            .map(whole)
            .or_else(|| users_per_minute.iter().copied().max())
            .unwrap_or(0),
        users_per_minute,
    }
}

fn retention(report: &Report, weeks: &[i64], today: i64) -> Vec<AnalyticsCohortInfo> {
    let mut users: HashMap<(&str, usize), i64> = HashMap::new();
    for row in &report.rows {
        // The nth week comes padded: `0001`.
        let week = row.dimension(1).and_then(|week| week.parse().ok());
        if let (Some(cohort), Some(week)) = (row.dimension(0), week) {
            users.insert((cohort, week), row.count(0));
        }
    }
    weeks
        .iter()
        .enumerate()
        .filter_map(|(index, start)| {
            let cohort = cohort_name(index);
            let active = |week: usize| users.get(&(cohort.as_str(), week)).copied().unwrap_or(0);
            let size = active(0);
            if size <= 0 {
                return None;
            }
            let retention = (0..weeks.len())
                .map(|week| {
                    let week_start = start + 7 * i64::try_from(week).ok()?;
                    (week_start <= today).then(|| active(week) as f64 / size as f64)
                })
                .collect();
            Some(AnalyticsCohortInfo {
                week_start: day(*start),
                users: size,
                retention,
            })
        })
        .collect()
}

fn version_stability(report: &Report) -> AnalyticsVersionStabilityInfo {
    let mut result = AnalyticsVersionStabilityInfo {
        current: Vec::new(),
        previous: Vec::new(),
    };
    let (Some(version), Some(users)) = (
        report.dimension_index("appVersion"),
        report.metric_index("activeUsers"),
    ) else {
        return result;
    };
    let platform = report.dimension_index("platform");
    let range = report.dimension_index("dateRange");
    let rate = report.metric_index("crashFreeUsersRate");
    for row in &report.rows {
        let Some(active_users) = row.metric(users).and_then(number) else {
            continue;
        };
        let Some(app_version) = row.dimension(version) else {
            continue;
        };
        let entry = AnalyticsVersionStabilityRow {
            app_version: app_version.to_string(),
            platform: platform
                .and_then(|index| row.dimension(index))
                .unwrap_or_default()
                .to_string(),
            active_users: active_users.round() as i64,
            crash_free_rate: rate.and_then(|index| row.metric(index)).and_then(number),
        };
        match range.and_then(|index| row.dimension(index)) {
            Some(PREVIOUS_RANGE | UNNAMED_PREVIOUS_RANGE) => result.previous.push(entry),
            _ => result.current.push(entry),
        }
    }
    result
}

#[cfg(test)]
mod tests {
    //! The iOS app's `AnalyticsDashboardServiceTests` and
    //! `AnalyticsWidgetSummaryServiceTests`.

    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::providers::google::error::GoogleRefusalReason;
    use crate::providers::google::test_support::{bodies_sent_to, host_client, shared, PROJECT};

    const RUN: &str = "/v1beta/properties/4321:runReport";
    const BATCH: &str = "/v1beta/properties/4321:batchRunReports";
    const REALTIME: &str = "/v1beta/properties/4321:runRealtimeReport";

    /// 2026-12-09 12:00 UTC, a Wednesday.
    fn now() -> i64 {
        1_796_817_600
    }

    fn reports(server: &MockServer) -> Arc<GoogleAnalyticsReports> {
        GoogleAnalyticsReports::with_clock(
            shared(host_client(&server.uri())),
            AuditBinding::default(),
            now,
        )
    }

    fn row(dimensions: &[&str], metrics: &[&str]) -> Value {
        let values = |values: &[&str]| -> Value {
            values
                .iter()
                .map(|value| json!({ "value": value }))
                .collect()
        };
        json!({ "dimensionValues": values(dimensions), "metricValues": values(metrics) })
    }

    async fn mount_property(server: &MockServer) {
        Mock::given(path(format!(
            "/v1beta1/projects/{PROJECT}/analyticsDetails"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "analyticsProperty": {"id": "4321", "displayName": "Aurora"}
        })))
        .expect(1)
        .mount(server)
        .await;
    }

    async fn mount(server: &MockServer, at: &str, request: Value, answer: Value) {
        Mock::given(method("POST"))
            .and(path(at))
            .and(body_partial_json(request))
            .respond_with(ResponseTemplate::new(200).set_body_json(answer))
            .expect(1)
            .mount(server)
            .await;
    }

    async fn mount_active_users(server: &MockServer) {
        mount(
            server,
            RUN,
            json!({"dimensions": [{"name": "date"}]}),
            json!({"rows": [
                row(&["20261209"], &["12.0", "70", "280"]),
                row(&["20261208"], &["10", "60", "270"]),
                row(&["(other)"], &["99", "99", "99"]),
            ]}),
        )
        .await;
    }

    async fn mount_realtime(server: &MockServer, times: u64) {
        Mock::given(path(REALTIME))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "rows": [row(&["0"], &["3"]), row(&["29"], &["5"]), row(&["30"], &["9"])],
                "totals": [row(&["RESERVED_TOTAL"], &["7"])]
            })))
            .expect(times)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn the_dashboard_maps_every_section() {
        let server = MockServer::start().await;
        mount_property(&server).await;
        mount_active_users(&server).await;
        mount_realtime(&server, 1).await;
        mount(
            &server,
            RUN,
            json!({"cohortSpec": {"cohortsRange": {"granularity": "WEEKLY"}}}),
            json!({"rows": [
                row(&["cohort_0", "0000"], &["100"]),
                row(&["cohort_0", "0001"], &["25"]),
                row(&["cohort_0", "0002"], &["10"]),
                row(&["cohort_1", "0000"], &["0"]),
                row(&["cohort_5", "0000"], &["50"]),
            ]}),
        )
        .await;
        mount(
            &server,
            BATCH,
            json!({"requests": [{"metrics": [{"name": "newUsers"}]}]}),
            json!({"reports": [
                {"metricHeaders": [{"name": "newUsers"}, {"name": "userEngagementDuration"},
                                   {"name": "activeUsers"}, {"name": "totalRevenue"}],
                 "rows": [row(&[], &["40", "6000", "50", "12.5"])],
                 "metadata": {"currencyCode": "BRL"}},
                {"rows": [row(&["open"], &["5"]), row(&["buy"], &["9"])]},
                {"rows": [row(&["buy"], &["2"]), row(&["open"], &["0"])]},
                {"rows": [row(&["Brazil"], &["30"])]},
                {"rows": [row(&["Android"], &["20"])]},
            ]}),
        )
        .await;
        mount(
            &server,
            BATCH,
            json!({"requests": [{"dimensions": [{"name": "appVersion"}]}]}),
            json!({"reports": [
                {"rows": [row(&["1.2.0"], &["33"])]},
                {"rows": [row(&["google", "organic"], &["8"])]},
                {"metricHeaders": [{"name": "crashFreeUsersRate"}], "rows": [row(&[], &["0.995"])]},
            ]}),
        )
        .await;

        let dashboard = reports(&server)
            .fetch_dashboard(PROJECT.into())
            .await
            .unwrap();

        let item = |name: &str, value| AnalyticsRankedInfo {
            name: name.into(),
            value,
        };
        assert_eq!(dashboard.property.property_id, "4321");
        assert_eq!(dashboard.property.display_name.as_deref(), Some("Aurora"));
        let latest = AnalyticsActiveUsersDay {
            date: "2026-12-09".into(),
            daily: 12,
            weekly: 70,
            monthly: 280,
        };
        assert_eq!(dashboard.active_users.latest.as_ref(), Some(&latest));
        assert_eq!(dashboard.active_users.days.len(), 2);
        assert_eq!(dashboard.active_users.days[0].date, "2026-12-08");
        assert_eq!(
            dashboard.key_metrics,
            Some(AnalyticsKeyMetricsInfo {
                new_users: 40,
                average_engagement_seconds: Some(120.0),
                total_revenue: 12.5,
                currency_code: "BRL".into()
            })
        );
        assert_eq!(dashboard.top_events, [item("buy", 9), item("open", 5)]);
        assert_eq!(dashboard.key_events, [item("buy", 2)]);
        assert_eq!(dashboard.countries, [item("Brazil", 30)]);
        assert_eq!(dashboard.platforms, [item("Android", 20)]);
        assert_eq!(dashboard.app_versions, [item("1.2.0", 33)]);
        assert_eq!(dashboard.acquisition, [item("google / organic", 8)]);
        assert_eq!(dashboard.crash_free_users_rate, Some(0.995));
        let realtime = dashboard.realtime.unwrap();
        assert_eq!(realtime.total_users, 7);
        assert_eq!(realtime.users_per_minute.len(), 30);
        assert_eq!(
            (realtime.users_per_minute[0], realtime.users_per_minute[29]),
            (3, 5)
        );
        assert_eq!(
            dashboard.retention,
            [
                AnalyticsCohortInfo {
                    week_start: "2026-10-25".into(),
                    users: 100,
                    retention: [1.0, 0.25, 0.1, 0.0, 0.0, 0.0].map(Some).to_vec()
                },
                // Week 1 started on Dec 6, week 2 is in the future.
                AnalyticsCohortInfo {
                    week_start: "2026-11-29".into(),
                    users: 50,
                    retention: vec![Some(1.0), Some(0.0), None, None, None, None]
                }
            ]
        );
    }

    #[tokio::test]
    async fn the_requests_are_the_ones_the_console_shows() {
        let server = MockServer::start().await;
        mount_property(&server).await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(&server)
            .await;
        reports(&server)
            .fetch_dashboard(PROJECT.into())
            .await
            .unwrap();

        let run = bodies_sent_to(&server, RUN).await;
        let core = run.iter().find(|b| b.get("cohortSpec").is_none()).unwrap();
        assert_eq!(
            *core,
            json!({
                "dimensions": [{"name": "date"}],
                "metrics": [{"name": "activeUsers"}, {"name": "active7DayUsers"}, {"name": "active28DayUsers"}],
                "dateRanges": [{"startDate": "30daysAgo", "endDate": "today"}],
                "orderBys": [{"dimension": {"dimensionName": "date"}, "desc": false}],
                "keepEmptyRows": true
            })
        );
        let cohort = run.iter().find(|b| b.get("cohortSpec").is_some()).unwrap();
        assert!(cohort.get("dateRanges").is_none());
        assert_eq!(
            cohort["cohortSpec"]["cohortsRange"],
            json!({"granularity": "WEEKLY", "startOffset": 0, "endOffset": 5})
        );
        assert_eq!(
            cohort["cohortSpec"]["cohorts"][5],
            json!({"name": "cohort_5", "dimension": "firstSessionDate",
                   "dateRange": {"startDate": "2026-11-29", "endDate": "2026-12-05"}})
        );
        let batches = bodies_sent_to(&server, BATCH).await;
        let acquisition = batches
            .iter()
            .flat_map(|b| b["requests"].as_array().unwrap())
            .find(|r| r["metrics"] == json!([{"name": "newUsers"}]))
            .unwrap();
        assert_eq!(
            *acquisition,
            json!({
                "dimensions": [{"name": "firstUserSource"}, {"name": "firstUserMedium"}],
                "metrics": [{"name": "newUsers"}],
                "dateRanges": [{"startDate": "30daysAgo", "endDate": "today"}],
                "orderBys": [{"metric": {"metricName": "newUsers"}, "desc": true}],
                "limit": 10
            })
        );
    }

    #[tokio::test]
    async fn only_the_active_users_report_is_required() {
        let server = MockServer::start().await;
        mount_property(&server).await;
        mount_active_users(&server).await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500))
            .with_priority(10)
            .mount(&server)
            .await;
        let dashboard = reports(&server)
            .fetch_dashboard(PROJECT.into())
            .await
            .unwrap();
        assert!(dashboard.active_users.latest.is_some());
        assert!(dashboard.key_metrics.is_none() && dashboard.realtime.is_none());
        assert!(dashboard.top_events.is_empty() && dashboard.retention.is_empty());
        assert_eq!(dashboard.crash_free_users_rate, None);
    }

    #[tokio::test]
    async fn a_missing_analytics_scope_is_reported_with_the_scope() {
        let server = MockServer::start().await;
        mount_property(&server).await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(403).set_body_json(json!({"error": {
                "status": "PERMISSION_DENIED",
                "details": [{"reason": "ACCESS_TOKEN_SCOPE_INSUFFICIENT"}]
            }})))
            .mount(&server)
            .await;
        let error = reports(&server)
            .fetch_dashboard(PROJECT.into())
            .await
            .err()
            .unwrap();
        let GoogleApiError::Refused { refusal } = error else {
            panic!("{error}");
        };
        assert_eq!(refusal.reason, GoogleRefusalReason::ScopeInsufficient);
        assert_eq!(
            refusal.required_scope,
            "https://www.googleapis.com/auth/analytics.readonly"
        );
    }

    #[tokio::test]
    async fn without_a_property_no_report_is_asked_for() {
        let server = MockServer::start().await;
        Mock::given(path(format!(
            "/v1beta1/projects/{PROJECT}/analyticsDetails"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
        .mount(&server)
        .await;
        let reports = reports(&server);
        assert!(matches!(
            reports.fetch_dashboard(PROJECT.into()).await,
            Err(GoogleApiError::NoAnalyticsProperty)
        ));
        assert!(matches!(
            reports.fetch_summary(PROJECT.into(), true).await,
            Err(GoogleApiError::NoAnalyticsProperty)
        ));
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn the_summary_reads_only_what_the_cards_draw() {
        let server = MockServer::start().await;
        mount_property(&server).await;
        mount_active_users(&server).await;
        mount_realtime(&server, 1).await;
        mount(
            &server,
            RUN,
            json!({"metrics": [{"name": "crashFreeUsersRate"}]}),
            json!({"metricHeaders": [{"name": "crashFreeUsersRate"}], "rows": [row(&[], &["0.98"])]}),
        )
        .await;
        let summary = reports(&server)
            .fetch_summary(PROJECT.into(), false)
            .await
            .unwrap();
        assert_eq!(summary.active_users.latest.unwrap().daily, 12);
        assert_eq!(summary.crash_free_users_rate, Some(0.98));
        assert_eq!(summary.realtime.unwrap().total_users, 7);
        assert_eq!(summary.version_stability, None);
        assert_eq!(bodies_sent_to(&server, RUN).await.len(), 2);
    }

    #[tokio::test]
    async fn version_stability_splits_the_two_windows() {
        let server = MockServer::start().await;
        mount_property(&server).await;
        mount_active_users(&server).await;
        mount(
            &server,
            RUN,
            stability_request(),
            json!({
                "dimensionHeaders": [{"name": "appVersion"}, {"name": "platform"}, {"name": "dateRange"}],
                "metricHeaders": [{"name": "activeUsers"}, {"name": "crashFreeUsersRate"}],
                "rows": [
                    row(&["2.0", "Android", "current"], &["90.6", "0.91"]),
                    row(&["1.9", "Android", "previous"], &["80", ""]),
                    row(&["1.8", "iOS", "date_range_1"], &["5", "1"]),
                    row(&["1.7", "iOS", "date_range_0"], &["n/a", "1"]),
                ]
            }),
        )
        .await;
        let stability = reports(&server)
            .fetch_summary(PROJECT.into(), true)
            .await
            .unwrap()
            .version_stability
            .unwrap();
        assert_eq!(
            stability.current,
            [AnalyticsVersionStabilityRow {
                app_version: "2.0".into(),
                platform: "Android".into(),
                active_users: 91,
                crash_free_rate: Some(0.91)
            }]
        );
        let previous: Vec<(&str, Option<f64>)> = stability
            .previous
            .iter()
            .map(|row| (row.app_version.as_str(), row.crash_free_rate))
            .collect();
        assert_eq!(previous, [("1.9", None), ("1.8", Some(1.0))]);
        assert_eq!(
            stability_request()["dateRanges"],
            json!([
                {"startDate": "6daysAgo", "endDate": "today", "name": "current"},
                {"startDate": "13daysAgo", "endDate": "7daysAgo", "name": "previous"}
            ])
        );
    }

    #[tokio::test]
    async fn active_users_can_be_read_for_any_period() {
        let server = MockServer::start().await;
        mount_property(&server).await;
        mount(
            &server,
            RUN,
            json!({"dateRanges": [{"startDate": "7daysAgo", "endDate": "today"}]}),
            json!({}),
        )
        .await;
        let users = reports(&server)
            .fetch_active_users(PROJECT.into(), 7)
            .await
            .unwrap();
        assert!(users.days.is_empty() && users.latest.is_none());
    }

    #[test]
    fn cohort_weeks_end_on_the_last_complete_saturday() {
        let weeks = |now: i64| -> Vec<String> {
            cohort_weeks(now.div_euclid(SECONDS_PER_DAY))
                .into_iter()
                .map(day)
                .collect()
        };
        assert_eq!(
            weeks(now()),
            [
                "2026-10-25",
                "2026-11-01",
                "2026-11-08",
                "2026-11-15",
                "2026-11-22",
                "2026-11-29"
            ]
        );
        // On Saturday 2026-12-12 that week is not complete yet; on Sunday it is.
        assert_eq!(weeks(1_797_076_800).last().unwrap(), "2026-11-29");
        assert_eq!(
            weeks(1_797_076_800 + SECONDS_PER_DAY).last().unwrap(),
            "2026-12-06"
        );
    }

    #[test]
    fn numbers_are_read_as_text_decimals_included() {
        for (text, expected) in [
            ("12", 12),
            ("12.0", 12),
            ("12.9", 12),
            ("", 0),
            ("x", 0),
            ("NaN", 0),
            ("1e300", i64::MAX),
        ] {
            assert_eq!(whole(text), expected, "{text}");
        }
    }

    #[test]
    fn the_realtime_total_falls_back_to_the_busiest_minute() {
        let report: Report =
            serde_json::from_value(json!({"rows": [row(&["1"], &["4"]), row(&["2"], &["6"])]}))
                .unwrap();
        assert_eq!(realtime(&report).total_users, 6);
        let empty: Report = serde_json::from_value(json!({})).unwrap();
        assert_eq!(realtime(&empty).total_users, 0);
        assert_eq!(key_metrics(&empty), None);
    }
}
