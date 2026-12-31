//! What each provider actually billed, beside what the gateway's token counters
//! and a routes file would estimate. Read-only, off unless `providers --billed`
//! asks, and the only code that holds an organization admin key (ADR 0007).
//!
//! Response shapes are from:
//! - <https://platform.claude.com/docs/en/api/beta/organization/cost_report/retrieve>
//! - <https://platform.claude.com/docs/en/manage-claude/usage-cost-api>
//! - <https://developers.openai.com/api/reference/resources/admin/subresources/organization/subresources/usage/methods/costs>
//!
//! Neither has been run against the real API: there was no admin key.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use k8s_openapi::jiff::Timestamp;
use reqwest::header::HeaderValue;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::gateway::Route;
use crate::prom::{self, ProviderUse};
use crate::trace;

const DAY: i64 = 86_400;
/// A year of daily buckets fits in far fewer; more means the cursor is looping.
const MAX_PAGES: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Anthropic,
    OpenAi,
}

impl Provider {
    const ALL: [Provider; 2] = [Provider::Anthropic, Provider::OpenAi];

    /// As the gateway's `api_provider` label spells it.
    fn name(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAi => "openai",
        }
    }

    fn key_var(self) -> &'static str {
        match self {
            Self::Anthropic => "ANTHROPIC_ADMIN_KEY",
            Self::OpenAi => "OPENAI_ADMIN_KEY",
        }
    }

    /// The override variable and the default base URL.
    fn base(self) -> (&'static str, &'static str) {
        match self {
            Self::Anthropic => ("TOKENGRID_ANTHROPIC_URL", "https://api.anthropic.com/"),
            Self::OpenAi => ("TOKENGRID_OPENAI_URL", "https://api.openai.com/"),
        }
    }
}

/// One provider's cost endpoint and the key for it. Deliberately not `Debug`.
pub struct Reader {
    provider: Provider,
    url: reqwest::Url,
    key: String,
}

#[derive(Deserialize)]
struct Page<B> {
    data: Vec<B>,
    has_more: bool,
    #[serde(rename = "next_page")]
    cursor: Option<String>,
}

#[derive(Deserialize)]
struct AnthropicBucket {
    starting_at: Timestamp,
    results: Vec<AnthropicCost>,
}

#[derive(Deserialize)]
struct AnthropicCost {
    /// Cents, as a decimal string.
    amount: String,
    currency: String,
}

#[derive(Deserialize)]
struct OpenAiBucket {
    start_time: i64,
    results: Vec<OpenAiCost>,
}

#[derive(Deserialize)]
struct OpenAiCost {
    amount: OpenAiAmount,
}

#[derive(Deserialize)]
struct OpenAiAmount {
    /// Dollars.
    value: f64,
    currency: String,
}

impl Reader {
    /// # Errors
    /// When `base` is not HTTPS (plain HTTP is allowed to this machine only).
    fn new(provider: Provider, key: String, base: &str) -> Result<Self> {
        let var = provider.base().0;
        let mut url =
            reqwest::Url::parse(base).with_context(|| format!("{var} is not a valid URL"))?;
        let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1"));
        ensure!(
            url.scheme() == "https" || (url.scheme() == "http" && local),
            "{var} must be https: an admin key is not sent over plain HTTP except to localhost"
        );
        if !url.path().ends_with('/') {
            let path = format!("{}/", url.path());
            url.set_path(&path);
        }
        let path = match provider {
            Provider::Anthropic => "v1/organizations/cost_report",
            Provider::OpenAi => "v1/organization/costs",
        };
        Ok(Self {
            provider,
            url: url.join(path)?,
            key,
        })
    }

    /// Dollars billed to the organization for the UTC days in `[from, to)`.
    ///
    /// # Errors
    /// On a network or HTTP failure or an unexpected response. The key is
    /// removed from the message.
    pub async fn billed(&self, from: i64, to: i64) -> Result<f64> {
        let _span = trace::span(
            "tokengrid.billing",
            [opentelemetry::KeyValue::new(
                "tokengrid.provider",
                self.provider.name(),
            )],
        );
        self.total(from, to).await.map_err(|e| {
            let text = self.redact(&format!("{e:#}"));
            anyhow!("{} cost report: {text}", self.provider.name())
        })
    }

    fn redact(&self, text: &str) -> String {
        text.replace(&self.key, "[redacted]")
    }

    async fn total(&self, from: i64, to: i64) -> Result<f64> {
        let mut client = reqwest::Client::builder()
            .timeout(Duration::from_mins(1))
            .connect_timeout(Duration::from_secs(10))
            // A redirect would carry the key to wherever it points.
            .redirect(reqwest::redirect::Policy::none());
        if self.url.scheme() == "http" {
            // Localhost only: never hand the key to a proxy in the clear.
            client = client.no_proxy();
        }
        let client = client.build()?;
        let mut cursor: Option<String> = None;
        let mut total = 0.0;
        for _ in 0..MAX_PAGES {
            cursor = match self.provider {
                Provider::Anthropic => {
                    // No `ending_at`: the docs do not say whether a bucket ending
                    // exactly there is kept, so later buckets are dropped here.
                    let start = Timestamp::from_second(from)?.to_string();
                    let page: Page<AnthropicBucket> = self
                        .page(&client, &[("starting_at", &start), ("limit", "31")], cursor)
                        .await?;
                    for bucket in page.data {
                        if bucket.starting_at.as_second() >= to {
                            continue;
                        }
                        for cost in bucket.results {
                            ensure!(cost.currency == "USD", "cost is not in USD");
                            let cents: f64 =
                                cost.amount.parse().context("amount is not a number")?;
                            total += cents / 100.0;
                        }
                    }
                    next(page.has_more, page.cursor)?
                }
                Provider::OpenAi => {
                    let (start, end) = (from.to_string(), to.to_string());
                    let page: Page<OpenAiBucket> = self
                        .page(
                            &client,
                            &[("start_time", &start), ("end_time", &end), ("limit", "180")],
                            cursor,
                        )
                        .await?;
                    for bucket in page.data {
                        if bucket.start_time >= to {
                            continue;
                        }
                        for cost in bucket.results {
                            ensure!(
                                cost.amount.currency.eq_ignore_ascii_case("usd"),
                                "cost is not in USD"
                            );
                            total += cost.amount.value;
                        }
                    }
                    next(page.has_more, page.cursor)?
                }
            };
            if cursor.is_none() {
                return Ok(total);
            }
        }
        bail!("more than {MAX_PAGES} pages")
    }

    async fn page<B: DeserializeOwned>(
        &self,
        client: &reqwest::Client,
        query: &[(&str, &str)],
        cursor: Option<String>,
    ) -> Result<Page<B>> {
        let mut req = client.get(self.url.clone()).query(query);
        if let Some(c) = &cursor {
            req = req.query(&[("page", c)]);
        }
        req = match self.provider {
            Provider::Anthropic => {
                let mut key = HeaderValue::from_str(&self.key)
                    .context("the admin key has characters a header cannot carry")?;
                key.set_sensitive(true);
                req.header("x-api-key", key)
                    .header("anthropic-version", "2026-10-21")
            }
            Provider::OpenAi => req.bearer_auth(&self.key),
        };
        let response = req.send().await?;
        let status = response.status();
        let body = response.text().await?;
        if !status.is_success() {
            // Redact before cutting, so no part of the key survives the cut.
            let body: String = self.redact(&body).chars().take(300).collect();
            bail!("HTTP {status}: {body}");
        }
        serde_json::from_str(&body).context("unexpected response")
    }
}

fn next(has_more: bool, cursor: Option<String>) -> Result<Option<String>> {
    if !has_more {
        return Ok(None);
    }
    cursor
        .filter(|c| !c.is_empty())
        .context("has_more without next_page")
        .map(Some)
}

/// A reader for every provider whose admin key is set. `var` reads the
/// environment.
///
/// # Errors
/// When no key is set, or a base URL override is refused. Nothing is requested.
pub fn readers(var: impl Fn(&str) -> Option<String>) -> Result<Vec<Reader>> {
    let set = |name| {
        var(name)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let mut found = Vec::new();
    for p in Provider::ALL {
        if let Some(key) = set(p.key_var()) {
            let (url_var, default) = p.base();
            let base = set(url_var);
            found.push(Reader::new(p, key, base.as_deref().unwrap_or(default))?);
        }
    }
    ensure!(
        !found.is_empty(),
        "set {} and/or {} to read what was billed",
        Provider::Anthropic.key_var(),
        Provider::OpenAi.key_var()
    );
    Ok(found)
}

#[derive(Debug, Serialize)]
pub struct Cost {
    pub billed_usd: f64,
    /// Gateway output tokens at the routes file's prices. `None` without
    /// `--routes`, without traffic, or when a route of this provider has no price.
    pub estimated_usd: Option<f64>,
    /// Billed less estimated.
    pub difference_usd: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct Billed {
    pub from: String,
    pub to: String,
    pub providers: BTreeMap<&'static str, Cost>,
    pub note: &'static str,
}

/// `providers --billed`: the gateway's routes and the bill, over the same days.
#[derive(Debug, Serialize)]
pub struct Report {
    pub routes: Vec<ProviderUse>,
    pub billed: Billed,
}

/// The last `hours`, rounded up to whole UTC days that have ended: the cost
/// APIs report by day.
#[must_use]
fn window(now: i64, hours: u32) -> (i64, i64) {
    let to = now - now.rem_euclid(DAY);
    (to - i64::from(hours.div_ceil(24).max(1)) * DAY, to)
}

fn estimate(rows: &[ProviderUse], prices: &[Route], provider: &str) -> Option<f64> {
    let mut mine = rows.iter().filter(|r| r.provider == provider).peekable();
    mine.peek()?;
    mine.map(|row| {
        let price = prices.iter().find(|p| p.name == row.route)?.price_per_mtok;
        Some(row.output_tokens * price / 1e6)
    })
    .sum()
}

/// # Errors
/// When the gateway's Prometheus or any configured provider cannot be read.
pub async fn report(
    prom_url: &str,
    readers: &[Reader],
    prices: &[Route],
    hours: u32,
) -> Result<Report> {
    let now = Timestamp::now().as_second();
    let (from, to) = window(now, hours);
    let routes = prom::providers_ago(
        prom_url,
        u64::try_from((to - from) / 60)?,
        u64::try_from(now - to)?,
    )
    .await?;
    let mut providers = BTreeMap::new();
    for reader in readers {
        let billed_usd = reader.billed(from, to).await?;
        let estimated_usd = estimate(&routes, prices, reader.provider.name());
        providers.insert(
            reader.provider.name(),
            Cost {
                billed_usd,
                estimated_usd,
                difference_usd: estimated_usd.map(|e| billed_usd - e),
            },
        );
    }
    Ok(Report {
        routes,
        billed: Billed {
            from: Timestamp::from_second(from)?.to_string(),
            to: Timestamp::from_second(to)?.to_string(),
            providers,
            note: "Whole UTC days. Billed is the whole organization, input and cached tokens \
                   included (Anthropic leaves out Priority Tier); the estimate is the gateway's \
                   output tokens only. The last day can still be filling in.",
        },
    })
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};

    use super::*;

    const KEY: &str = "sk-ant-admin01-SECRET";
    // 2025-08-01 and 2025-08-02, UTC.
    const AUG1: i64 = 1_754_006_400;
    const AUG2: i64 = AUG1 + DAY;

    /// Answers one canned response per request and returns the request heads.
    fn serve(responses: Vec<(u16, String)>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = std::thread::spawn(move || {
            responses
                .into_iter()
                .map(|(status, body)| {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut head = Vec::new();
                    let mut buf = [0; 1024];
                    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                        let n = stream.read(&mut buf).unwrap();
                        assert!(n > 0, "request ended early");
                        head.extend_from_slice(&buf[..n]);
                    }
                    write!(
                        stream,
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                    String::from_utf8(head).unwrap()
                })
                .collect()
        });
        (base, seen)
    }

    // The documented example, trimmed to a day per page.
    fn anthropic_page(day: u8, amount: &str, next: Option<&str>) -> (u16, String) {
        let page = serde_json::json!({
            "data": [{
                "starting_at": format!("2025-08-0{day}T00:00:00Z"),
                "ending_at": format!("2025-08-0{}T00:00:00Z", day + 1),
                "results": [{
                    "amount": amount, "currency": "USD", "context_window": "0-200k",
                    "cost_type": "tokens", "model": "claude-opus-5-5",
                    "token_type": "output_tokens", "workspace_id": null
                }]
            }],
            "has_more": next.is_some(),
            "next_page": next
        });
        (200, page.to_string())
    }

    #[tokio::test]
    async fn anthropic_cents_are_summed_over_pages_inside_the_window() {
        let (base, seen) = serve(vec![
            anthropic_page(1, "123.45", Some("page_abc")),
            // Starts at the window's end, so it is not counted.
            anthropic_page(2, "99999", None),
        ]);
        let reader = Reader::new(Provider::Anthropic, KEY.into(), &base).unwrap();
        let billed = reader.billed(AUG1, AUG2).await.unwrap();
        assert!((billed - 1.2345).abs() < 1e-9, "{billed}");
        let seen = seen.join().unwrap();
        assert!(
            seen[0].starts_with(
                "GET /v1/organizations/cost_report?starting_at=2025-08-01T00%3A00%3A00Z&limit=31 "
            ),
            "{}",
            seen[0]
        );
        assert!(seen[0].contains(&format!("x-api-key: {KEY}")));
        assert!(seen[0].contains("anthropic-version: "));
        assert!(seen[1].contains("page=page_abc"));
    }

    #[tokio::test]
    async fn openai_dollars_are_summed_over_pages_with_a_bearer_key() {
        // The documented example response.
        let page = |value: f64, next: Option<&str>| {
            let body = serde_json::json!({
                "object": "page",
                "data": [{
                    "object": "bucket", "start_time": AUG1, "end_time": AUG2,
                    "results": [{
                        "object": "organization.costs.result",
                        "amount": { "value": value, "currency": "usd" },
                        "line_item": null, "project_id": null
                    }]
                }],
                "has_more": next.is_some(),
                "next_page": next
            });
            (200, body.to_string())
        };
        let (base, seen) = serve(vec![page(0.06, Some("p2")), page(1.0, None)]);
        let reader = Reader::new(Provider::OpenAi, "sk-admin-x".into(), &base).unwrap();
        assert!((reader.billed(AUG1, AUG2).await.unwrap() - 1.06).abs() < 1e-9);
        let seen = seen.join().unwrap();
        assert!(seen[0].starts_with(&format!(
            "GET /v1/organization/costs?start_time={AUG1}&end_time={AUG2}&limit=180 "
        )));
        assert!(seen[0].contains("authorization: Bearer sk-admin-x"));
        assert!(seen[1].contains("page=p2"));
    }

    #[tokio::test]
    async fn an_error_never_carries_the_key() {
        // Echoed in an error body across the cut, and in a body that does not parse.
        let long = format!("{}{KEY}", "x".repeat(290));
        let odd = serde_json::json!({ "data": KEY, "has_more": false }).to_string();
        for response in [(401, long), (200, odd)] {
            let (base, seen) = serve(vec![response]);
            let reader = Reader::new(Provider::Anthropic, KEY.into(), &base).unwrap();
            let e = format!("{:?}", reader.billed(AUG1, AUG2).await.unwrap_err());
            assert!(!e.contains("sk-ant"), "{e}");
            assert!(e.contains("anthropic cost report"), "{e}");
            seen.join().unwrap();
        }
    }

    #[tokio::test]
    async fn more_pages_with_no_cursor_is_an_error_not_a_short_total() {
        let body = r#"{"data":[],"has_more":true,"next_page":null}"#;
        let (base, seen) = serve(vec![(200, body.into())]);
        let reader = Reader::new(Provider::OpenAi, "k".into(), &base).unwrap();
        let e = reader.billed(AUG1, AUG2).await.unwrap_err();
        assert!(e.to_string().contains("next_page"), "{e}");
        seen.join().unwrap();
    }

    #[test]
    fn plain_http_is_refused_except_to_this_machine() {
        let ok = |base| Reader::new(Provider::OpenAi, KEY.into(), base).is_ok();
        assert!(ok("https://proxy.example/openai"));
        assert!(ok("http://localhost:9/"));
        assert!(ok("http://127.0.0.1:9"));
        for base in [
            "http://api.openai.com",
            "http://127.0.0.1.evil.example",
            "http://127.0.0.1@evil.example",
            "ftp://localhost",
            "not a url",
        ] {
            assert!(!ok(base), "{base}");
        }
        let e = readers(|v| match v {
            "OPENAI_ADMIN_KEY" => Some(KEY.into()),
            "TOKENGRID_OPENAI_URL" => Some("http://evil.example".into()),
            _ => None,
        })
        .err()
        .unwrap()
        .to_string();
        assert!(e.contains("https") && !e.contains(KEY), "{e}");
    }

    #[test]
    fn with_no_key_the_error_names_the_variables() {
        let e = readers(|v| (v == "OPENAI_ADMIN_KEY").then(|| "  ".to_owned()))
            .err()
            .unwrap()
            .to_string();
        assert!(e.contains("ANTHROPIC_ADMIN_KEY") && e.contains("OPENAI_ADMIN_KEY"));
        let one = readers(|v| (v == "ANTHROPIC_ADMIN_KEY").then(|| KEY.to_owned())).unwrap();
        assert!(one.len() == 1 && one[0].provider == Provider::Anthropic);
    }

    #[test]
    fn the_window_is_whole_days_that_have_ended() {
        assert_eq!(window(AUG2 + 5, 24), (AUG1, AUG2));
        assert_eq!(window(AUG2, 1), (AUG1, AUG2));
        assert_eq!(window(AUG2 + DAY - 1, 25), (AUG2 - 2 * DAY, AUG2));
    }

    #[test]
    fn an_estimate_needs_a_price_for_every_route() {
        let row = |route: &str, tokens: f64| ProviderUse {
            provider: "openai".into(),
            model: "chat".into(),
            route: route.into(),
            requests: 1.0,
            failed: 0.0,
            failed_share: 0.0,
            output_tokens: tokens,
        };
        let price: Route =
            serde_json::from_str(r#"{"name":"a","price_per_mtok":2.0,"tokens_per_min_limit":1}"#)
                .unwrap();
        let prices = [price];
        let got = estimate(&[row("a", 3e6)], &prices, "openai").unwrap();
        assert!((got - 6.0).abs() < 1e-9);
        assert!(estimate(&[row("a", 3e6), row("b", 1.0)], &prices, "openai").is_none());
        assert!(estimate(&[row("a", 3e6)], &prices, "anthropic").is_none());
        assert!(estimate(&[row("a", 3e6)], &[], "openai").is_none());
    }
}
