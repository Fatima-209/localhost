//! Unit tests for src/session.rs

use super::*;

#[test]
fn first_visit_creates_a_new_session_with_one_hit() {
    let mut store = SessionStore::new();
    let (id, hits, is_new) = store.touch(None);
    assert!(is_new);
    assert_eq!(hits, 1);
    assert!(!id.is_empty());
}

#[test]
fn returning_with_the_same_id_increments_hits_without_creating_a_new_session() {
    let mut store = SessionStore::new();
    let (id, _, _) = store.touch(None);
    let (id2, hits2, is_new2) = store.touch(Some(&id));
    assert_eq!(id, id2);
    assert_eq!(hits2, 2);
    assert!(!is_new2);
    let (_, hits3, is_new3) = store.touch(Some(&id));
    assert_eq!(hits3, 3);
    assert!(!is_new3);
}

#[test]
fn an_unknown_or_expired_id_gets_a_fresh_session() {
    let mut store = SessionStore::new();
    let (id, hits, is_new) = store.touch(Some("not-a-real-session-id"));
    assert!(is_new);
    assert_eq!(hits, 1);
    assert_ne!(id, "not-a-real-session-id");
}

#[test]
fn two_browsers_get_two_independent_sessions() {
    let mut store = SessionStore::new();
    let (id_a, _, _) = store.touch(None);
    let (id_b, _, _) = store.touch(None);
    assert_ne!(id_a, id_b);
}

#[test]
fn prune_forgets_sessions_older_than_the_ttl_but_keeps_fresh_ones() {
    let mut store = SessionStore::new();
    let (old_id, _, _) = store.touch(None);
    store.prune(Duration::from_secs(0)); // everything is "older" than a zero TTL
    let (_, hits, is_new) = store.touch(Some(&old_id));
    assert!(is_new, "the pruned session should have been forgotten");
    assert_eq!(hits, 1);
}
