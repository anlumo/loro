//! `remove_step` takes one step off a stack and leaves the document as it is
//! (context/undo-history-boundaries.md, "A step can be removed").
//!
//! What the other steps then do is compared with a manager that never had the
//! step: there the same edit was made with an excluded origin.

use loro::{
    CounterSpan, InnerUndoManager, LoroDoc, LoroList, LoroMap, LoroText, UndoOrRedo,
    ValueOrContainer,
};
use rand::{rngs::StdRng, Rng, SeedableRng};
use serde_json::json;

mod common;
use common::{deep_json, peer, send};

struct Pair {
    a: LoroDoc,
    b: LoroDoc,
    undo: InnerUndoManager,
}

impl Pair {
    fn new() -> Self {
        let (a, b) = (peer(1), peer(2));
        a.get_text("text").insert(0, "base").unwrap();
        for list in ["list", "strokes"] {
            a.get_list(list).insert(0, "first").unwrap();
        }
        a.get_movable_list("movable").insert(0, "first").unwrap();
        a.get_map("map").insert("there", 0).unwrap();
        a.commit();
        send(&a, &b);
        let undo = InnerUndoManager::new(a.inner());
        undo.set_merge_interval(0);
        undo.add_exclude_origin_prefix("excluded");
        Self { a, b, undo }
    }

    fn step(&self, edit: impl FnOnce(&LoroDoc)) -> CounterSpan {
        edit(&self.a);
        self.a.commit();
        self.undo.top_undo_span().unwrap()
    }

    fn remote(&self, edit: impl FnOnce(&LoroDoc)) {
        send(&self.a, &self.b);
        edit(&self.b);
        self.b.commit();
        send(&self.b, &self.a);
    }

    fn remove(&self, span: CounterSpan) {
        let before = (self.a.oplog_vv(), deep_json(&self.a));
        assert!(self.undo.remove_step(UndoOrRedo::Undo, span).unwrap());
        assert_eq!((self.a.oplog_vv(), deep_json(&self.a)), before);
        assert!(!self.undo.remove_step(UndoOrRedo::Undo, span).unwrap());
    }
}

#[test]
fn the_steps_around_a_removed_one_are_undone_and_redone() {
    let pair = Pair::new();
    let text = pair.a.get_text("text");
    pair.step(|_| text.insert(0, "one ").unwrap());
    let two = pair.step(|_| text.insert(0, "two ").unwrap());
    pair.step(|_| text.insert(0, "three ").unwrap());
    pair.remove(two);
    assert_eq!(pair.undo.undo_count(), 2);
    for _ in 0..3 {
        assert!(pair.undo.undo().unwrap());
        assert_eq!(text.to_string(), "two one base");
        assert!(pair.undo.undo().unwrap());
        assert_eq!(text.to_string(), "two base");
        assert!(!pair.undo.undo().unwrap());
        assert!(pair.undo.redo().unwrap());
        assert!(pair.undo.redo().unwrap());
        assert_eq!(text.to_string(), "three two one base");
    }
}

/// The erased stroke comes back as another container, and the step that made
/// it still knows it.
#[test]
fn an_older_step_finds_the_copy_of_what_it_made() {
    let pair = Pair::new();
    let strokes = pair.a.get_list("strokes");
    strokes.delete(0, 1).unwrap();
    pair.a.commit();
    pair.undo.clear();
    let stroke = |n: usize| {
        pair.step(|_| {
            let stroke = strokes.insert_container(n, LoroMap::new()).unwrap();
            stroke.insert("name", n as i64).unwrap();
        })
    };
    for n in 0..3 {
        stroke(n);
    }
    pair.step(|_| strokes.delete(2, 1).unwrap());
    let layer = pair.step(|a| {
        a.get_map("map")
            .insert_container("layer", LoroMap::new())
            .unwrap();
    });
    pair.remote(|b| {
        let layer = b.get_map("map").get("layer").unwrap();
        let layer = layer.into_container().unwrap().into_map().unwrap();
        layer.insert("theirs", 1).unwrap();
    });
    pair.remove(layer);
    let names = |n: usize| (0..n).map(|n| json!({ "name": n })).collect::<Vec<_>>();
    for left in [3, 2, 1, 0] {
        assert!(pair.undo.undo().unwrap());
        assert_eq!(deep_json(&pair.a)["strokes"], json!(names(left)));
    }
    assert_eq!(deep_json(&pair.a)["map"]["layer"], json!({ "theirs": 1 }));
}

/// What it wrote into a container is also in the copy that an undo has made of
/// that since.
#[test]
fn its_changes_are_in_the_copy_of_a_container() {
    let pair = Pair::new();
    let strokes = pair.a.get_list("strokes");
    let points = strokes.insert_container(0, LoroList::new()).unwrap();
    pair.a.commit();
    pair.undo.clear();
    pair.step(|_| points.insert(0, "mine").unwrap());
    let removed = pair.step(|_| {
        points.insert(0, "x").unwrap();
        points.insert(0, "y").unwrap();
    });
    pair.step(|_| strokes.delete(0, 1).unwrap());
    assert!(pair.undo.undo().unwrap());
    pair.remove(removed);
    assert!(pair.undo.undo().unwrap());
    assert_eq!(deep_json(&pair.a)["strokes"], json!([["y", "x"], "first"]));
}

/// A group goes on where somebody else edits another container.
#[test]
fn a_group_with_an_import_in_it_can_be_removed() {
    let pair = Pair::new();
    let text = pair.a.get_text("text");
    pair.step(|_| text.insert(0, "one ").unwrap());
    pair.undo.group_start().unwrap();
    pair.step(|_| text.insert(0, "a ").unwrap());
    pair.remote(|b| b.get_map("map").insert("theirs", 1).unwrap());
    let group = pair.step(|_| text.insert(0, "b ").unwrap());
    pair.undo.group_end();
    assert_eq!(pair.undo.undo_count(), 2);
    pair.step(|_| text.insert(0, "two ").unwrap());
    pair.remove(group);
    assert!(pair.undo.undo().unwrap());
    assert!(pair.undo.undo().unwrap());
    assert_eq!(text.to_string(), "b a base");
    assert_eq!(
        deep_json(&pair.a)["map"],
        json!({ "there": 0, "theirs": 1 })
    );
}

#[test]
fn a_redo_step_can_be_removed() {
    let pair = Pair::new();
    let map = pair.a.get_map("map");
    for key in ["a", "b", "c"] {
        pair.step(|_| map.insert(key, 1).unwrap());
    }
    pair.undo.undo().unwrap();
    pair.undo.undo().unwrap();
    let b = pair.undo.top_redo_span().unwrap();
    assert!(pair.undo.remove_step(UndoOrRedo::Redo, b).unwrap());
    assert!(pair.undo.redo().unwrap());
    assert!(!pair.undo.redo().unwrap());
    assert_eq!(
        deep_json(&pair.a)["map"],
        json!({ "there": 0, "a": 1, "c": 1 })
    );
}

#[test]
fn a_paused_manager_removes_nothing() {
    let pair = Pair::new();
    let span = pair.step(|a| a.get_map("map").insert("a", 1).unwrap());
    pair.undo.pause();
    assert!(!pair.undo.remove_step(UndoOrRedo::Undo, span).unwrap());
    pair.undo.resume();
    assert_eq!(pair.undo.undo_count(), 1);
}

fn edit(doc: &LoroDoc, dice: &mut StdRng, kinds: &[u32], value: &str) {
    let text_at = |text: &LoroText, dice: &mut StdRng| {
        let len = text.len_unicode();
        if len > 2 && dice.gen_ratio(1, 3) {
            let at = dice.gen_range(0..len - 1);
            text.delete(at, 2).unwrap();
        } else {
            text.insert(dice.gen_range(0..=len), value).unwrap();
        }
    };
    let list_at = |list: &LoroList, dice: &mut StdRng| {
        let len = list.len();
        if len > 0 && dice.gen_ratio(2, 5) {
            list.delete(dice.gen_range(0..len), 1).unwrap();
        } else {
            list.insert(dice.gen_range(0..=len), value).unwrap();
        }
    };
    match kinds[dice.gen_range(0..kinds.len())] {
        0 => text_at(&doc.get_text("text"), dice),
        1 => list_at(&doc.get_list("list"), dice),
        2 => {
            let list = doc.get_movable_list("movable");
            let len = list.len();
            match dice.gen_range(0..6) {
                0 if len > 0 => list.delete(dice.gen_range(0..len), 1).unwrap(),
                1 if len > 0 => list
                    .mov(dice.gen_range(0..len), dice.gen_range(0..len))
                    .unwrap(),
                2 | 3 if len > 0 => list.set(dice.gen_range(0..len), value).unwrap(),
                _ => list.insert(dice.gen_range(0..=len), value).unwrap(),
            }
        }
        3 => {
            let map = doc.get_map("map");
            let key = ["k0", "k1"][dice.gen_range(0..2)];
            // Deleting a missing key is an op that changes nothing, which the
            // history does not show as a change: left out
            if dice.gen_ratio(1, 4) && map.get(key).is_some() {
                map.delete(key).unwrap();
            } else {
                map.insert(key, value).unwrap();
            }
        }
        // containers in a list: made, written into, deleted
        _ => {
            let strokes = doc.get_list("strokes");
            let len = strokes.len();
            let at = dice.gen_range(0..=len);
            match dice.gen_range(0..6) {
                0 if at < len => strokes.delete(at, 1).unwrap(),
                1..=3 if at < len => {
                    if let Some(ValueOrContainer::Container(stroke)) = strokes.get(at) {
                        let stroke = stroke.into_map().unwrap();
                        let points = stroke.get("points").unwrap();
                        let points = points.into_container().unwrap().into_list().unwrap();
                        list_at(&points, dice);
                        stroke.insert("last", value).unwrap();
                    }
                }
                _ => {
                    let stroke = strokes.insert_container(at, LoroMap::new()).unwrap();
                    let points = stroke.insert_container("points", LoroList::new()).unwrap();
                    points.insert(0, value).unwrap();
                }
            }
        }
    }
}

/// One script twice: a step that is removed, and the same edit that was never
/// one. `kinds` are the containers it is about.
fn compare(seed: u64, kinds: &[u32]) -> usize {
    let mut ends = Vec::new();
    for excluded in [false, true] {
        let mut dice = StdRng::seed_from_u64(seed);
        let pair = Pair::new();
        let mut states = Vec::new();
        let mut turn = |pair: &Pair, dice: &mut StdRng, most: usize| {
            let value = format!("v{}", states.len());
            let (kind, steps) = (dice.gen_range(0..8), pair.undo.undo_count());
            match kind {
                0..=2 => {
                    edit(&pair.a, dice, kinds, &value);
                    pair.a.commit();
                }
                3 | 4 => pair.remote(|b| edit(b, dice, kinds, &value)),
                // never as far as the step itself
                5 | 6 if steps > most => drop(pair.undo.undo().unwrap()),
                7 => drop(pair.undo.redo().unwrap()),
                _ => {}
            }
            states.push((deep_json(&pair.a), pair.a.oplog_vv()));
        };
        for _ in 0..dice.gen_range(1..8) {
            turn(&pair, &mut dice, 0);
        }
        let before = pair.a.oplog_vv();
        let older = pair.undo.undo_count();
        if excluded {
            pair.a.set_next_commit_origin("excluded");
        }
        edit(&pair.a, &mut dice, kinds, "removed");
        pair.a.commit();
        if pair.a.oplog_vv() == before {
            return 0;
        }
        // a step forgets what could be done again, and any other edit does not
        pair.undo.clear_redo();
        let span = pair.undo.top_undo_span();
        // dead steps on top are dropped by the undo that finds them, with the
        // step below them if that is dead as well: so not as far as that
        let floor = older + usize::from(!excluded) + 1;
        for _ in 0..dice.gen_range(0..8) {
            turn(&pair, &mut dice, floor);
        }
        if !excluded {
            let removed = pair.undo.remove_step(UndoOrRedo::Undo, span.unwrap());
            if !removed.unwrap() {
                return 0;
            }
        }
        for _ in 0..25 {
            turn(&pair, &mut dice, 0);
            assert!(pair.undo.undo_count() + pair.undo.redo_count() < 60);
        }
        for _ in 0..40 {
            pair.undo.undo().unwrap();
        }
        states.push((deep_json(&pair.a), pair.a.oplog_vv()));
        send(&pair.a, &pair.b);
        assert_eq!(deep_json(&pair.a), deep_json(&pair.b), "{seed}");
        ends.push(states);
    }
    for (at, (removed, never)) in ends[0].iter().zip(&ends[1]).enumerate() {
        assert_eq!(removed, never, "seed {seed}, kinds {kinds:?}, turn {at}");
    }
    1
}

#[test]
fn the_others_do_what_they_do_without_it() {
    for kinds in [&[0][..], &[1], &[2], &[3], &[4], &[0, 1, 2, 3, 4]] {
        let compared: usize = (0..60).map(|seed| compare(seed, kinds)).sum();
        assert!(compared > 40, "{kinds:?}: only {compared}");
    }
}
