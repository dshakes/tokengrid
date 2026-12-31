//! The journal as a `JetStream` stream (ADR 0008): one message per line, and a
//! publish that the server refuses unless it follows the line it was linked to.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use async_nats::jetstream::{self, context, message::PublishMessage, stream};
use async_nats::{ConnectOptions, ServerAddr};
use futures_util::StreamExt;

use super::{Chain, Line, link};

/// For connecting, for each request and for each acknowledgement.
const TIMEOUT: Duration = Duration::from_secs(5);
/// Reads outstanding at once while verifying.
const IN_FLIGHT: usize = 64;
/// Publishes tried before an append gives up on a contended journal.
const ATTEMPTS: u32 = 16;

/// A parsed journal URL. `Display` never shows credentials.
struct Address {
    server: ServerAddr,
    /// `scheme://host:port`, without userinfo.
    shown: String,
    stream: String,
    user: Option<String>,
    password: Option<String>,
}

impl std::fmt::Display for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.shown, self.stream)
    }
}

impl std::str::FromStr for Address {
    type Err = anyhow::Error;

    /// Errors never repeat the input: it may hold a password.
    fn from_str(s: &str) -> Result<Self> {
        const SHAPE: &str = "--journal expects nats://host:4222/<stream>";
        let mut url = s.parse::<ServerAddr>().context(SHAPE)?.into_inner();
        ensure!(url.host_str().is_some_and(|h| !h.is_empty()), SHAPE);
        ensure!(url.query().is_none() && url.fragment().is_none(), SHAPE);
        let stream = url.path().trim_start_matches('/').to_owned();
        ensure!(
            (1..=255).contains(&stream.len())
                && stream
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "{SHAPE}: the stream name is letters, digits, `-` and `_`"
        );
        let user = Some(url.username().to_owned()).filter(|u| !u.is_empty());
        let password = url.password().map(str::to_owned);
        ensure!(
            !user.iter().chain(&password).any(|v| v.contains('%')),
            "credentials with special characters are not read from the URL: use NATS_TOKEN or NATS_CREDS"
        );
        url.set_path("");
        url.set_password(None)
            .and_then(|()| url.set_username(""))
            .map_err(|()| anyhow!(SHAPE))?;
        let shown = url.as_str().trim_end_matches('/').to_owned();
        Ok(Self {
            server: ServerAddr::from_url(url)?,
            shown,
            stream,
            user,
            password,
        })
    }
}

fn config(name: &str, replicas: usize) -> stream::Config {
    stream::Config {
        name: name.to_owned(),
        subjects: vec![format!("{name}.entries")],
        storage: stream::StorageType::File,
        retention: stream::RetentionPolicy::Limits,
        // A full account refuses new entries; it never drops old ones.
        discard: stream::DiscardPolicy::New,
        deny_delete: true,
        deny_purge: true,
        num_replicas: replicas,
        ..Default::default()
    }
}

/// The settings of an existing stream that are not what this journal would set.
fn differences(have: &stream::Config, want: &stream::Config) -> Vec<&'static str> {
    [
        ("subjects", have.subjects != want.subjects),
        ("storage", have.storage != want.storage),
        ("retention", have.retention != want.retention),
        ("discard", have.discard != want.discard),
        ("deny_delete", !have.deny_delete),
        ("deny_purge", !have.deny_purge),
        ("replicas", have.num_replicas != want.num_replicas),
        ("max_messages", have.max_messages > 0),
        (
            "max_messages_per_subject",
            have.max_messages_per_subject > 0,
        ),
        ("max_bytes", have.max_bytes > 0),
        ("max_age", !have.max_age.is_zero()),
    ]
    .into_iter()
    .filter_map(|(name, differs)| differs.then_some(name))
    .collect()
}

fn parse(payload: &[u8]) -> Result<Line> {
    serde_json::from_slice(payload).context("a journal message is not a journal entry")
}

pub(super) struct Remote {
    js: jetstream::Context,
    at: Address,
}

impl Remote {
    /// Connect only: nothing on the server is created or changed.
    pub(super) async fn connect(url: &str) -> Result<Self> {
        let at: Address = url.parse()?;
        let mut options = ConnectOptions::new()
            .name("tokengrid")
            .connection_timeout(TIMEOUT)
            .require_tls(at.server.tls_required());
        // A private certificate authority, for servers whose certificate the system does not trust.
        if let Ok(ca) = std::env::var("NATS_CA") {
            options = options.add_root_certificates(ca.into());
        }
        if let Ok(path) = std::env::var("NATS_CREDS") {
            options = options
                .credentials_file(&path)
                .await
                .with_context(|| format!("cannot read NATS_CREDS {path}"))?;
        } else if let Ok(token) = std::env::var("NATS_TOKEN") {
            options = options.token(token);
        } else if let (Some(user), Some(password)) = (&at.user, &at.password) {
            options = options.user_and_password(user.clone(), password.clone());
        } else if let Some(token) = &at.user {
            options = options.token(token.clone());
        }
        let client = tokio::time::timeout(TIMEOUT, options.connect(at.server.clone()))
            .await
            .with_context(|| format!("timed out connecting to journal {at}"))?
            .with_context(|| format!("cannot connect to journal {at}"))?;
        let js = context::ContextBuilder::new()
            .timeout(TIMEOUT)
            .build(client);
        Ok(Self { js, at })
    }

    /// Connect for writing: create the stream if it is missing and verify what it holds.
    pub(super) async fn open(url: &str, replicas: usize) -> Result<Self> {
        let remote = Self::connect(url).await?;
        let want = config(&remote.at.stream, replicas);
        let have = match remote.js.get_stream(&want.name).await {
            Ok(s) => s,
            Err(e) if missing(&e) => {
                // Another writer may create it first; then read what it made.
                if let Err(e) = remote.js.create_stream(want.clone()).await {
                    remote.stream().await.context(e)?;
                }
                remote.stream().await?
            }
            Err(e) => return Err(e).with_context(|| format!("journal {}", remote.at)),
        };
        let differs = differences(&have.cached_info().config, &want);
        if !differs.is_empty() {
            eprintln!(
                "journal {}: the stream exists with other settings ({}); left as it is",
                remote.at,
                differs.join(", ")
            );
        }
        remote.verify().await?;
        Ok(remote)
    }

    async fn stream(&self) -> Result<stream::Stream> {
        self.js
            .get_stream(&self.at.stream)
            .await
            .with_context(|| format!("cannot open journal {}", self.at))
    }

    fn subject(&self) -> String {
        format!("{}.entries", self.at.stream)
    }

    /// The last line and its stream sequence, asked of the stream's leader.
    async fn head<I>(&self, stream: &stream::Stream<I>) -> Result<Option<(u64, Line)>> {
        match stream
            .get_last_raw_message_by_subject(&self.subject())
            .await
        {
            Ok(m) => Ok(Some((m.sequence, parse(&m.payload)?))),
            Err(e) if e.kind() == stream::LastRawMessageErrorKind::NoMessageFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("cannot read journal {}", self.at)),
        }
    }

    pub(super) async fn append(&self, entry: &serde_json::Value) -> Result<()> {
        let failed = || format!("cannot write to journal {}", self.at);
        let stream = self
            .js
            .get_stream_no_info(&self.at.stream)
            .await
            .with_context(failed)?;
        let mut read_failed = false;
        for attempt in 1..=ATTEMPTS {
            let head = match self.head(&stream).await {
                Ok(head) => head,
                // The stream may be electing a leader. A read is safe to ask again;
                // a publish that timed out is not, and is never repeated.
                Err(_) if !read_failed => {
                    read_failed = true;
                    continue;
                }
                Err(e) => return Err(e).with_context(failed),
            };
            let line = link(head.as_ref().map(|(_, l)| l), entry.clone())?;
            let publish = PublishMessage::build()
                .payload(serde_json::to_vec(&line)?.into())
                .expected_stream(&self.at.stream)
                .expected_last_subject_sequence(head.map_or(0, |(seq, _)| seq));
            let ack = self
                .js
                .send_publish(self.subject(), publish)
                .await
                .with_context(failed)?;
            match ack.await {
                Ok(_) => return Ok(()),
                Err(e) if e.kind() == context::PublishErrorKind::WrongLastSequence => {}
                Err(e) => return Err(e).with_context(failed),
            }
            // Another writer got there first. Uneven waits keep two from staying in step.
            let jitter = std::time::UNIX_EPOCH.elapsed()?.subsec_nanos() % (attempt * 4);
            tokio::time::sleep(Duration::from_millis(jitter.into())).await;
        }
        bail!("{}: other writers won {ATTEMPTS} times in a row", failed())
    }

    /// Read the stream from the start and check the chain.
    ///
    /// Each message is asked of the leader by sequence. A consumer would be faster to
    /// write but can be placed on a server that is down, and then nothing can be read.
    pub(super) async fn verify(&self) -> Result<usize> {
        let failed = || format!("cannot read journal {}", self.at);
        let stream = self.stream().await?;
        let Some((end, _)) = self.head(&stream).await? else {
            return Ok(0);
        };
        let subject = self.subject();
        let mut messages = futures_util::stream::iter(1..=end)
            .map(|seq| stream.get_raw_message(seq))
            .buffered(IN_FLIGHT);
        let mut chain = Chain::default();
        while let Some(message) = messages.next().await {
            match message {
                Ok(m) if m.subject.as_str() == subject => chain.push(&parse(&m.payload)?)?,
                // Another subject, or a hole: a missing line shows in the next one.
                Ok(_) => {}
                Err(e) if e.kind() == stream::LastRawMessageErrorKind::NoMessageFound => {}
                Err(e) => return Err(e).with_context(failed),
            }
        }
        usize::try_from(chain.len).context("journal too long")
    }

    pub(super) async fn recent(&self, n: usize) -> Result<Vec<String>> {
        let stream = self.stream().await?;
        let Some((end, _)) = self.head(&stream).await? else {
            return Ok(Vec::new());
        };
        let start = end.saturating_sub((n as u64).saturating_sub(1)).max(1);
        let mut lines = Vec::new();
        for seq in start..=end {
            let message = stream
                .get_raw_message(seq)
                .await
                .with_context(|| format!("cannot read journal {}", self.at))?;
            lines.push(String::from_utf8_lossy(&message.payload).into_owned());
        }
        Ok(lines)
    }
}

fn missing(e: &context::GetStreamError) -> bool {
    matches!(
        e.kind(),
        context::GetStreamErrorKind::JetStream(e)
            if e.error_code() == jetstream::ErrorCode::STREAM_NOT_FOUND
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_url_and_never_shows_its_credentials() {
        let a: Address = "nats://ops:hunter2@nats.lab:4222/journal".parse().unwrap();
        assert_eq!(a.to_string(), "nats://nats.lab:4222/journal");
        assert_eq!(a.stream, "journal");
        assert_eq!(a.user.as_deref(), Some("ops"));
        assert_eq!(a.password.as_deref(), Some("hunter2"));
        assert!(a.server.username().is_none() && a.server.password().is_none());
        let token: Address = "tls://s3cret@h/j_1-x".parse().unwrap();
        assert!(!token.to_string().contains("s3cret"));
        assert!(token.server.tls_required());
    }

    #[test]
    fn rejects_bad_urls_without_repeating_them() {
        for bad in [
            "nats://u:hunter2@h:4222",
            "nats://u:hunter2@h:4222/",
            "nats://u:hunter2@h/a.b",
            "nats://u:hunter2@h/a/b",
            "nats://u:hunter2@h/a*",
            "nats://u:hunter2@h/s?x=1",
            "nats://u:hunter2@h:notaport/s",
            "nats://u:hunter2%21@h/s",
            "nats:///s",
        ] {
            let Err(e) = bad.parse::<Address>() else {
                panic!("accepted {bad}");
            };
            assert!(!format!("{e:#}").contains("hunter2"), "{e:#}");
        }
    }

    #[test]
    fn reports_how_an_existing_stream_differs() {
        let want = config("j", 3);
        assert!(differences(&want, &want).is_empty());
        let mut have = config("j", 1);
        have.deny_purge = false;
        have.max_messages = 10;
        assert_eq!(
            differences(&have, &want),
            ["deny_purge", "replicas", "max_messages"]
        );
    }

    /// The server for the tests below, when one is offered.
    fn server() -> Option<String> {
        let url = std::env::var("TOKENGRID_TEST_NATS").ok();
        if url.is_none() {
            println!("skipped: set TOKENGRID_TEST_NATS to a JetStream URL");
        }
        url.map(|u| u.trim_end_matches('/').to_owned())
    }

    fn fresh(server: &str, test: &str) -> String {
        let nanos = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        format!("{server}/tg-{test}-{nanos}")
    }

    async fn write(remote: &Remote, writer: &str, n: usize) {
        for i in 0..n {
            remote
                .append(&serde_json::json!({ "writer": writer, "i": i }))
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn appends_and_verifies_on_a_server() {
        let Some(server) = server() else { return };
        let url = fresh(&server, "append");
        let path = std::path::Path::new(&url);
        // Verifying a journal nobody has written creates nothing.
        assert!(super::super::verify(path).await.is_err());
        for i in 0..3 {
            super::super::append(path, &serde_json::json!({ "i": i }))
                .await
                .unwrap();
        }
        assert_eq!(super::super::verify(path).await.unwrap(), 3);
        let last = super::super::recent(path, 2).await.unwrap();
        assert_eq!(last.len(), 2);
        assert_eq!(parse(last[1].as_bytes()).unwrap().seq, 2);
        let remote = Remote::connect(&url).await.unwrap();
        let stream = remote.stream().await.unwrap();
        assert!(
            stream.delete_message(1).await.is_err(),
            "deletes are denied"
        );
        remote.js.delete_stream(&remote.at.stream).await.unwrap();
    }

    #[tokio::test]
    async fn two_writers_share_one_chain() {
        let Some(server) = server() else { return };
        let url = fresh(&server, "writers");
        let a = Remote::open(&url, 1).await.unwrap();
        let b = Remote::open(&url, 1).await.unwrap();
        tokio::join!(write(&a, "a", 20), write(&b, "b", 20));
        assert_eq!(a.verify().await.unwrap(), 40);
        a.js.delete_stream(&a.at.stream).await.unwrap();
    }

    #[tokio::test]
    async fn a_message_that_breaks_the_chain_stops_writers() {
        let Some(server) = server() else { return };
        let url = fresh(&server, "junk");
        let remote = Remote::open(&url, 1).await.unwrap();
        write(&remote, "a", 1).await;
        let junk = r#"{"seq":1,"ts":0,"prev":"","entry":{},"hash":""}"#;
        remote
            .js
            .publish(remote.subject(), junk.into())
            .await
            .unwrap()
            .await
            .unwrap();
        assert!(remote.append(&serde_json::json!({})).await.is_err());
        assert!(Remote::open(&url, 1).await.is_err());
        remote.js.delete_stream(&remote.at.stream).await.unwrap();
    }
}
