//! Names for friends' servers tunnelled here: `http://cool-game.benjamin.localhost:3000`.
//!
//! Every `*.localhost` name is loopback (RFC 6761 §6.3): browsers resolve it themselves, as do
//! macOS's and glibc's resolvers, so the name reaches the tunnel listener on its port with no
//! hosts file, proxy or elevation. It is a site of its own, apart from plain `localhost` and from
//! every other friend's name, so it shares no host cookies with them (cookies ignore ports, so
//! `localhost:<port>` shares all of them with every local app). Chrome and Firefox also refuse
//! `Domain=localhost` from it (no public-suffix entry, so the default `*` rule); WebKit takes
//! such a cookie and sends it to all of `localhost`.
//!
//! The friend's part is the security boundary, so it never changes or passes to another friend:
//! each friend gets a label once, unique among everyone ever labelled ([`name_friends`]), and
//! keeps it when they rename and after they are removed. Below it the friend names freely (their project's title): it is their site.

use std::collections::BTreeSet;

use crate::store::State;

/// Longest label made from a name, well inside DNS's 63.
const MAX_LABEL: usize = 32;
/// The label of a friend whose name leaves nothing.
const FALLBACK_LABEL: &str = "friend";

/// `text` as a DNS label: transliterated to ASCII, lowercase letters and digits with single
/// dashes between words, at most [`MAX_LABEL`] long. Empty if nothing is left. Never holds
/// `--`, so never reads as an IDN (`xn--`).
pub(crate) fn label(text: &str) -> String {
    let mut label = String::new();
    for c in deunicode::deunicode(text).chars() {
        if c.is_ascii_alphanumeric() {
            if label.len() == MAX_LABEL {
                break;
            }
            label.push(c.to_ascii_lowercase());
        } else if !label.is_empty() && !label.ends_with('-') && label.len() < MAX_LABEL - 1 {
            label.push('-');
        }
    }
    label.truncate(label.trim_end_matches('-').len());
    label
}

/// Gives each friend without one a host label ([`State::host_labels`]), in the order they were
/// added: their name as a [`label`], numbered (`max-2`) when someone else holds it.
pub(crate) fn name_friends(state: &mut State) {
    let mut unnamed: Vec<_> = state
        .friends
        .iter()
        .filter(|(id, _)| !state.host_labels.contains_key(*id))
        .map(|(id, friend)| (friend.added_at, *id, label(&friend.name)))
        .collect();
    unnamed.sort();
    let mut taken: BTreeSet<String> = state.host_labels.values().cloned().collect();
    for (_, id, base) in unnamed {
        let base = Some(base)
            .filter(|base| !base.is_empty())
            .unwrap_or_else(|| FALLBACK_LABEL.to_owned());
        let free = std::iter::once(base.clone())
            .chain((2..).map(|n| format!("{base}-{n}")))
            .find(|candidate| !taken.contains(candidate))
            .expect("unbounded");
        taken.insert(free.clone());
        state.host_labels.insert(id, free);
    }
}

/// `cool-game.benjamin.localhost`, or `benjamin.localhost` without a project (or one whose
/// title leaves nothing).
pub(crate) fn host(friend_label: &str, project_title: Option<&str>) -> String {
    match project_title
        .map(label)
        .filter(|project| !project.is_empty())
    {
        Some(project) => format!("{project}.{friend_label}.localhost"),
        None => format!("{friend_label}.localhost"),
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use iroh::SecretKey;

    use super::*;
    use crate::store::Friend;

    #[test]
    fn labels_are_dns_labels() {
        for (text, expected) in [
            ("benjamin", "benjamin"),
            ("Benjamin's Laptop", "benjamin-s-laptop"),
            ("  cool_game!! v2 ", "cool-game-v2"),
            ("Jörg Łukasz", "jorg-lukasz"),
            ("王", "wang"),
            ("xn--80ak6aa92e", "xn-80ak6aa92e"),
            ("evil.example.com", "evil-example-com"),
            ("a:b/c@d", "a-b-c-d"),
            ("---", ""),
            ("", ""),
        ] {
            assert_eq!(label(text), expected, "{text:?}");
        }
        let long = label(&"ab ".repeat(40));
        assert!(long.len() <= MAX_LABEL && !long.ends_with('-'), "{long}");
        assert_eq!(label(&"x".repeat(100)).len(), MAX_LABEL);
    }

    #[test]
    fn hosts_stay_under_the_friend() {
        assert_eq!(
            host("benjamin", Some("Cool Game")),
            "cool-game.benjamin.localhost"
        );
        assert_eq!(
            host("benjamin", Some("a.b.evil")),
            "a-b-evil.benjamin.localhost"
        );
        assert_eq!(host("benjamin", Some("!!")), "benjamin.localhost");
        assert_eq!(host("benjamin", None), "benjamin.localhost");
    }

    fn friend(name: &str, minute: u32) -> Friend {
        Friend::new(
            name.into(),
            Utc.with_ymd_and_hms(2026, 1, 1, 0, minute, 0).unwrap(),
        )
    }

    fn labels(state: &State) -> Vec<(&str, &str)> {
        let mut labels: Vec<_> = state
            .friends
            .iter()
            .map(|(id, f)| (f.name.as_str(), state.host_labels[id].as_str()))
            .collect();
        labels.sort();
        labels
    }

    #[test]
    fn friends_get_unique_labels_that_never_move() {
        let id = || SecretKey::generate().public();
        let mut state = State::default();
        let (first, second) = (id(), id());
        // Inserted out of order: the earlier friend keeps the plain name.
        state.friends.insert(second, friend("Max", 2));
        state.friends.insert(first, friend("max", 1));
        state.friends.insert(id(), friend("", 3));
        state.friends.insert(id(), friend("!!", 4));
        name_friends(&mut state);
        assert_eq!(state.host_labels[&first], "max");
        assert_eq!(state.host_labels[&second], "max-2");
        assert_eq!(
            labels(&state),
            [
                ("", "friend"),
                ("!!", "friend-2"),
                ("Max", "max-2"),
                ("max", "max")
            ]
        );

        // Renaming to another friend's name takes nothing from them.
        state.friends.get_mut(&second).unwrap().name = "Benjamin".into();
        let mut renamed = state.clone();
        name_friends(&mut renamed);
        assert_eq!(renamed, state);

        // A newcomer named like a held label is numbered past it.
        let late = id();
        state.friends.insert(late, friend("max", 9));
        name_friends(&mut state);
        assert_eq!(state.host_labels[&late], "max-3");
    }

    #[test]
    fn a_removed_friends_label_passes_to_nobody_else() {
        let id = || SecretKey::generate().public();
        let mut state = State::default();
        let max = id();
        state.friends.insert(max, friend("Max", 1));
        name_friends(&mut state);
        state.friends.remove(&max);

        let other = id();
        state.friends.insert(other, friend("Max", 2));
        name_friends(&mut state);
        assert_eq!(state.host_labels[&other], "max-2");

        // Back again, they get their own.
        state.friends.insert(max, friend("Max", 3));
        name_friends(&mut state);
        assert_eq!(state.host_labels[&max], "max");
    }
}
