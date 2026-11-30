//! Whether a newer release of this app is out, from its releases on GitHub. The request carries
//! nothing about the user, and nothing a friend's app says has a part in it.

use std::time::{Duration, SystemTime};

use anyhow::Context;
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, USER_AGENT};
use semver::Version;
use serde::Deserialize;
use tokio::sync::Mutex;

/// The latest published release: neither a draft nor a pre-release.
const LATEST_RELEASE: &str =
    "https://api.github.com/repos/paukraft/coop-for-t3code/releases/latest";
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// After a check that failed.
const RETRY_INTERVAL: Duration = Duration::from_secs(60 * 60);
const TIMEOUT: Duration = Duration::from_secs(10);

/// Looks for a newer release when asked, at most once per [`CHECK_INTERVAL`].
pub struct Updates {
    url: String,
    /// Held during a check, so callers meanwhile share it.
    last: Mutex<Last>,
}

#[derive(Default)]
struct Last {
    /// When GitHub was last asked, by the wall clock, which runs on while the computer sleeps,
    /// and how long that holds.
    checked: Option<(SystemTime, Duration)>,
    latest: Option<Version>,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
}

impl Default for Updates {
    fn default() -> Self {
        Self::at(LATEST_RELEASE.to_owned())
    }
}

impl Updates {
    fn at(url: String) -> Self {
        Self {
            url,
            last: Mutex::default(),
        }
    }

    /// The latest release's version if it is newer than this app; `None` also while that is
    /// unknown.
    pub async fn newer(&self) -> Option<Version> {
        let mut last = self.last.lock().await;
        // A clock set back since makes it due.
        let due = last
            .checked
            .is_none_or(|(at, wait)| at.elapsed().map_or(true, |since| since >= wait));
        if due {
            let wait = match latest(&self.url).await {
                Ok(latest) => {
                    last.latest = latest;
                    CHECK_INTERVAL
                }
                Err(error) => {
                    tracing::info!("checking for an update: {error:#}");
                    RETRY_INTERVAL
                }
            };
            last.checked = Some((SystemTime::now(), wait));
        }
        let current = Version::parse(env!("CARGO_PKG_VERSION")).expect("cargo checks it");
        last.latest.clone().filter(|latest| *latest > current)
    }
}

/// The latest release's version, `None` if there is no release.
async fn latest(url: &str) -> anyhow::Result<Option<Version>> {
    let response = reqwest::Client::builder()
        .timeout(TIMEOUT)
        .build()?
        .get(url)
        // GitHub requires one.
        .header(USER_AGENT, "coop-for-t3code")
        .header(ACCEPT, "application/vnd.github+json")
        .send()
        .await?;
    if response.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let Release { tag_name } = response.error_for_status()?.json().await?;
    // Parsed strictly: the version goes into the prompt the user gives their agent.
    tag_name
        .strip_prefix('v')
        .and_then(|version| Version::parse(version).ok())
        .map(Some)
        .with_context(|| format!("release tag {tag_name:?} is no version"))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// Answers every request with `status` and a release tagged `tag`; counts them.
    async fn github(status: u16, tag: &str) -> (Updates, Arc<AtomicUsize>) {
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let body = serde_json::json!({ "tag_name": tag, "name": "x" }).to_string();
        let app = axum::Router::new().fallback(move || {
            count.fetch_add(1, Ordering::Relaxed);
            let body = body.clone();
            async move { (axum::http::StatusCode::from_u16(status).unwrap(), body) }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        (Updates::at(url), asked)
    }

    #[tokio::test]
    async fn only_a_newer_version_is_offered() {
        let current = concat!("v", env!("CARGO_PKG_VERSION"));
        for (status, tag, newer) in [
            (200, "v999.0.0", Some("999.0.0")),
            (200, current, None),
            (200, "v0.0.1", None),
            (200, "999.0.0", None),
            (200, "v999.0.0; rm -rf ~", None),
            (404, "v999.0.0", None),
            (500, "v999.0.0", None),
        ] {
            let (updates, _) = github(status, tag).await;
            let found = updates.newer().await.map(|version| version.to_string());
            assert_eq!(found.as_deref(), newer, "{status} {tag}");
        }
    }

    #[tokio::test]
    async fn github_is_asked_again_only_once_due() {
        for (status, wait) in [(200, CHECK_INTERVAL), (500, RETRY_INTERVAL)] {
            let (updates, asked) = github(status, "v999.0.0").await;
            let first = updates.newer().await;
            assert_eq!(updates.newer().await, first);
            assert_eq!(asked.load(Ordering::Relaxed), 1, "{status}");
            updates.last.lock().await.checked = Some((SystemTime::now() - wait, wait));
            assert_eq!(updates.newer().await, first);
            assert_eq!(asked.load(Ordering::Relaxed), 2, "{status}");
        }
    }
}
