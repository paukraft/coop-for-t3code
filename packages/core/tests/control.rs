mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::{befriend, eventually, node, online, restart};
use coop_core::store::{ProjectShare, Share, SharePolicy, ThreadId};
use coop_core::{EndpointId, Node, NodeEvent};

fn granted(node: &Node, friend: &EndpointId) -> (Vec<String>, Vec<u16>) {
    let remote = node
        .friend(friend)
        .and_then(|friend| friend.remote)
        .unwrap_or_default();
    (
        remote.scopes,
        remote.ports.iter().map(|shared| shared.port).collect(),
    )
}

#[tokio::test]
async fn policy_changes_are_pushed_live() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let mut events = max.events();

    let policy = SharePolicy {
        share: Share {
            projects: BTreeMap::from([("game".into(), ProjectShare::default())]),
            extra_ports: BTreeSet::from([7777]),
            ..Share::default()
        },
        ..SharePolicy::default()
    };
    pau.set_share_policy(&max.id(), policy.clone()).unwrap();
    assert_eq!(pau.share_policy(&max.id()), Some(policy.clone()));
    eventually("grants pushed", || {
        granted(&max, &pau.id())
            == (
                vec!["orchestration:read".into(), "orchestration:operate".into()],
                vec![7777],
            )
    })
    .await;
    assert!(
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| event == NodeEvent::Link(pau.id())),
        "the UI hears about it"
    );
    let remote = max.friend(&pau.id()).and_then(|friend| friend.remote);
    assert_eq!(remote.unwrap().projects, ["game"]);

    // Threads Max created are theirs, not the share's: a policy edit keeps them.
    let mine = BTreeMap::from([("game".to_owned(), BTreeSet::from([ThreadId::new("mine")]))]);
    pau.store()
        .update(|state| state.friends.get_mut(&max.id()).unwrap().created_threads = mine.clone())
        .unwrap();
    pau.set_share_policy(&max.id(), SharePolicy::default())
        .unwrap();
    pau.set_share_policy(&max.id(), policy.clone()).unwrap();
    let kept = pau
        .store()
        .read(|state| state.friends[&max.id()].created_threads.clone());
    assert_eq!(kept, mine);

    // A change the store doesn't see: the host discovers a dev server.
    let mut with_dev_servers = policy.clone();
    with_dev_servers.share.share_dev_servers = true;
    pau.set_share_policy(&max.id(), with_dev_servers).unwrap();
    pau.host.discover(5173);
    eventually("discovered port pushed", || {
        granted(&max, &pau.id()).1 == [5173, 7777]
    })
    .await;

    pau.set_share_policy(
        &max.id(),
        SharePolicy {
            paused: true,
            ..policy
        },
    )
    .unwrap();
    eventually("pause pushed: the base scopes alone", || {
        granted(&max, &pau.id()) == (vec!["orchestration:read".into()], vec![])
    })
    .await;

    pau.set_display_name("Pau K").unwrap();
    eventually("rename pushed", || {
        max.friend(&pau.id()).unwrap().name == "Pau K"
    })
    .await;
    assert!(online(&max, &pau.id()) && online(&pau, &max.id()));
}

/// Restarts each side in turn: one is the control dialler, the other the knocker.
#[tokio::test]
async fn reconnects_after_either_side_restarts() {
    let (pau, max) = (node("Pau").await, node("Max").await);
    befriend(&pau, &max).await;
    let max = restart(&pau, max).await;
    let pau = restart(&max, pau).await;
    assert_eq!(pau.friend(&max.id()).unwrap().name, "Max");
}
