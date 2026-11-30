//! Signed asset and upload URLs T3 minted on a friend's request. Those URLs are bearer
//! credentials on routes without other auth, so the HTTP policy serves only these, and only
//! while the share they were minted under still covers what they reach.
//!
//! An HTML page's token also serves the page's sub-resources (`/api/assets/<token>/<path>`,
//! T3's `previewDependency`), each judged here on its own: inside the share, from the folder the
//! page lies in.

use crate::http::decode_segment;
use crate::policy::Policy;
use crate::rpc::Guard;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

const ASSET_ROUTE: &str = "/api/assets/";

/// Oldest URLs are forgotten first; T3 Code re-mints what it still shows.
const MAX_URLS: usize = 4096;

/// A URL T3 signed for the friend, with the check its request passed (see `Event::UrlMinted`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MintedUrl {
    url: String,
    expires_at_ms: Option<u64>,
    guard: Guard,
    /// For an HTML page: the folder it lies in, as named, which T3 serves its sub-resources from.
    page: Option<PathBuf>,
}

impl MintedUrl {
    pub(crate) fn new(
        url: String,
        expires_at_ms: Option<u64>,
        guard: Guard,
        page: Option<PathBuf>,
    ) -> MintedUrl {
        MintedUrl {
            url,
            expires_at_ms,
            guard,
            page,
        }
    }

    /// The URL's path, as the friend's client requests it.
    pub fn url(&self) -> &str {
        &self.url
    }

    fn live(&self, policy: &Policy, now_ms: u64) -> bool {
        self.expires_at_ms.is_none_or(|at| now_ms < at) && self.guard.check(policy).is_ok()
    }

    /// Whether `rest` (still percent-encoded, below the token) names a file inside the share in
    /// the page's folder, joined as T3 joins it.
    fn serves(&self, policy: &Policy, rest: &str) -> bool {
        let Some(folder) = self.page.as_deref().and_then(|f| f.to_str()) else {
            return false;
        };
        let segments: Option<Vec<String>> = rest.split('/').map(decode_segment).collect();
        segments.is_some_and(|segments| {
            policy
                .sandbox()
                .resolve_in(folder, &segments.join("/"))
                .is_some()
        })
    }
}

/// `/api/assets/<token>/` and what follows it.
fn split_asset(path: &str) -> Option<(&str, &str)> {
    let token_len = path.strip_prefix(ASSET_ROUTE)?.find('/')?;
    let at = ASSET_ROUTE.len() + token_len + 1;
    Some((&path[..at], &path[at..]))
}

#[derive(Clone, Debug, Default)]
pub struct MintedUrls {
    urls: HashMap<String, MintedUrl>,
    order: VecDeque<String>,
    /// HTML pages' `/api/assets/<token>/` → their URL.
    pages: HashMap<String, String>,
}

impl MintedUrls {
    pub fn insert(&mut self, minted: MintedUrl) {
        if minted.page.is_some()
            && let Some((token, _)) = split_asset(&minted.url)
        {
            self.pages.insert(token.to_owned(), minted.url.clone());
        }
        if self
            .urls
            .insert(minted.url.clone(), minted.clone())
            .is_none()
        {
            self.order.push_back(minted.url);
        }
        while self.order.len() > MAX_URLS {
            if let Some(oldest) = self.order.pop_front() {
                self.urls.remove(&oldest);
                self.pages.retain(|_, url| *url != oldest);
            }
        }
    }

    /// Whether `path` is a URL minted for this friend, or a sub-resource of an HTML page minted
    /// for them, that has not expired at `now_ms` and that the current share still allows.
    pub fn allows(&self, policy: &Policy, path: &str, now_ms: u64) -> bool {
        if let Some(minted) = self.urls.get(path) {
            return minted.live(policy, now_ms);
        }
        split_asset(path).is_some_and(|(token, rest)| {
            self.pages
                .get(token)
                .and_then(|url| self.urls.get(url))
                .is_some_and(|page| page.live(policy, now_ms) && page.serves(policy, rest))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;
    use crate::ids::ThreadId;

    fn always(url: &str, expires_at_ms: Option<u64>) -> MintedUrl {
        MintedUrl::new(url.into(), expires_at_ms, Guard::Always, None)
    }

    #[test]
    fn only_unexpired_minted_urls_are_allowed() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let policy = Policy::new(&grant, &world);
        let mut urls = MintedUrls::default();
        urls.insert(always("/api/assets/a/sig", Some(100)));
        urls.insert(always("/api/attachments/upload/t", None));
        assert!(urls.allows(&policy, "/api/assets/a/sig", 99));
        assert!(!urls.allows(&policy, "/api/assets/a/sig", 100));
        assert!(urls.allows(&policy, "/api/attachments/upload/t", u64::MAX));
        assert!(!urls.allows(&policy, "/api/assets/a/other", 0));
    }

    #[test]
    fn urls_stop_working_when_the_share_narrows() {
        let mut grant = fixtures::grant();
        let world = fixtures::world();
        let mut urls = MintedUrls::default();
        let url = "/api/assets/shot/sig";
        urls.insert(MintedUrl::new(
            url.into(),
            None,
            Guard::Thread(ThreadId::new("t-shared")),
            None,
        ));
        assert!(urls.allows(&Policy::new(&grant, &world), url, 0));
        grant.projects.remove("p-shared");
        assert!(!urls.allows(&Policy::new(&grant, &world), url, 0));
    }

    #[test]
    fn capacity_is_bounded() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let policy = Policy::new(&grant, &world);
        let mut urls = MintedUrls::default();
        for i in 0..=MAX_URLS {
            urls.insert(always(&format!("/api/assets/{i}/s"), None));
        }
        assert!(!urls.allows(&policy, "/api/assets/0/s", 0));
        assert!(urls.allows(&policy, &format!("/api/assets/{MAX_URLS}/s"), 0));
        assert_eq!(urls.order.len(), MAX_URLS);
    }
}
