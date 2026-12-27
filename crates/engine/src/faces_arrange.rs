//! Putting the unnamed faces in order on a thread of its own: the ones the named faces recognise first, the most
//! certain first, then look-alikes next to each other (`faces.unnamed`).
//!
//! Every unnamed face is compared with every named person, and the look-alike order is a pass over pairs of faces, so
//! the session never waits for them unless a command asks it to. [`arrange`] takes what the last run worked out and
//! compares only what changed since: a naming changes one person's faces, so the unnamed faces are compared with that
//! person again and with nobody else. The look-alike order is worked out again only when the faces in it change.
//!
//! A name is suggested from the best and the second-best person alone ([`matching::suggest`]). So for each face the
//! few best people are kept with their scores, and a bound that everybody else stays under ([`Entry`]): what is kept
//! grows with the number of faces, not with faces times people.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use lightcraft_faces::matching;
use rayon::prelude::*;

/// Most faces put in order of likeness, of those no name is suggested for (that order is a pass over every pair).
pub(crate) const MAX_ARRANGED: usize = 1500;

/// How many of the best people are kept for each face. Two are enough to suggest a name; the others let a person whose
/// score falls be replaced without comparing the face with everybody again.
const KEPT: usize = 4;

pub(crate) type Embedding = Arc<[f32]>;

/// What a face is looked up by. An [`Order`] keeps the embeddings it was made from, so while it lives no other face can
/// have the address of one of them; a face embedded again has another address, and is a new face here.
fn address(embedding: &Embedding) -> usize {
    Arc::as_ptr(embedding).cast::<f32>().addr()
}

fn same_faces(a: &[Embedding], b: &[Embedding]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| Arc::ptr_eq(a, b))
}

/// Someone named in the library.
pub(crate) struct Person {
    /// The lower-cased name.
    pub key: String,
    /// The name as first seen, which is what a suggestion shows.
    pub shown: String,
    pub faces: Vec<Embedding>,
}

/// What a run is asked to put in order.
pub(crate) struct Input {
    pub people: Vec<Person>,
    /// Every unnamed face that has an embedding.
    pub faces: Vec<Embedding>,
    pub threshold: f32,
    pub margin: f32,
}

/// The people of a run, as the faces are compared with them.
struct People<'a> {
    all: &'a [Person],
    by_key: HashMap<&'a str, usize>,
    galleries: Vec<Vec<&'a [f32]>>,
    /// Those whose named faces are not the ones the last run compared with.
    changed: Vec<usize>,
}

impl<'a> People<'a> {
    fn new(all: &'a [Person], last: &Order) -> People<'a> {
        let by_key = all.iter().enumerate().map(|(i, p)| (p.key.as_str(), i)).collect();
        let galleries = all.iter().map(|p| p.faces.iter().map(|e| &e[..]).collect()).collect();
        let is_changed = |p: &Person| last.people.get(&p.key).is_none_or(|faces| !same_faces(faces, &p.faces));
        let changed = all.iter().enumerate().filter(|(_, p)| is_changed(p)).map(|(i, _)| i).collect();
        People { all, by_key, galleries, changed }
    }

    fn score(&self, face: &Embedding, person: usize) -> Option<f32> {
        matching::person_score(face, self.galleries.get(person)?, matching::TOP_FACES)
    }

    /// Best first; people with the same score by name, so the order never depends on how it was reached.
    fn sort(&self, scores: &mut [(usize, f32)]) {
        let shown = |i: usize| self.all.get(i).map_or("", |p| p.shown.as_str());
        scores.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| shown(a.0).cmp(shown(b.0))));
    }
}

/// What is kept for one face: the people most like it with their scores, best first, each above `bound`; and `bound`,
/// which no other person's score is above (`None`: there is nobody else).
#[derive(Clone, Default)]
struct Entry {
    top: Vec<(Arc<str>, f32)>,
    bound: Option<f32>,
}

/// What comparing one face gave: what to keep, the name to suggest, and how many people it was compared with.
struct Scored {
    entry: Entry,
    suggestion: Option<(String, f32)>,
    compared: usize,
}

impl Entry {
    /// From `scores`, which hold everybody who can be ahead of `bound`, best first.
    fn settle(people: &People, input: &Input, scores: &[(usize, f32)], bound: Option<f32>, compared: usize) -> Scored {
        let ranked: Vec<matching::Ranked> = scores
            .iter()
            .take(2)
            .filter_map(|(i, score)| Some(matching::Ranked { name: people.all.get(*i)?.shown.clone(), score: *score, faces: 0 }))
            .collect();
        let suggestion = matching::suggest(&ranked, input.threshold, input.margin).map(|s| (s.name, s.score));
        // the first one not kept is the new bound, and whoever only ties with it is not known to be ahead of it
        let bound = scores.get(KEPT).map(|(_, score)| *score).or(bound);
        let top = scores
            .iter()
            .take(KEPT)
            .filter(|(_, score)| bound.is_none_or(|bound| *score > bound))
            .filter_map(|(i, score)| Some((Arc::from(people.all.get(*i)?.key.as_str()), *score)))
            .collect();
        Scored { entry: Entry { top, bound }, suggestion, compared }
    }

    /// The face compared with everybody.
    fn fresh(face: &Embedding, people: &People, input: &Input) -> Scored {
        let mut scores: Vec<(usize, f32)> = (0..people.all.len()).filter_map(|i| Some((i, people.score(face, i)?))).collect();
        people.sort(&mut scores);
        Entry::settle(people, input, &scores, None, people.all.len())
    }

    /// The face compared only with the people who changed since this was kept. `None` when that is not enough to know
    /// its two best people: too many of the kept ones changed or fell under the bound.
    fn after(&self, face: &Embedding, people: &People, changed: &HashSet<usize>, input: &Input) -> Option<Scored> {
        let mut scores: Vec<(usize, f32)> = self
            .top
            .iter()
            .filter_map(|(key, score)| Some((*people.by_key.get(&**key)?, *score)))
            .filter(|(i, _)| !changed.contains(i))
            .chain(people.changed.iter().filter_map(|i| Some((*i, people.score(face, *i)?))))
            .collect();
        people.sort(&mut scores);
        if let Some(bound) = self.bound {
            // only the people above the bound are known to be ahead of everybody not listed
            scores.retain(|(_, score)| *score > bound);
            if scores.len() < 2 {
                return None;
            }
        }
        Some(Entry::settle(people, input, &scores, self.bound, people.changed.len()))
    }
}

/// What a run worked out: the faces in order, a name for some, and what the next run starts from.
#[derive(Default)]
pub(crate) struct Order {
    /// The faces as they are listed: those a name is suggested for, the most certain first, then the others.
    faces: Vec<Embedding>,
    places: HashMap<usize, usize>,
    suggestions: Vec<Option<(String, f32)>>,
    /// What is kept for the face at each place.
    entries: Vec<Entry>,
    /// How many of `faces` have a suggestion.
    suggested: usize,
    /// The faces put in look-alike order, as they came. In that order they follow the suggested ones in `faces`.
    near: Vec<Embedding>,
    /// The named faces of each person the entries were worked out with.
    people: HashMap<String, Vec<Embedding>>,
    /// How many times an unnamed face was compared with a person for this.
    compared: usize,
    /// How many faces were put in look-alike order for this (none when the last run's order was taken over).
    chained: usize,
}

impl Order {
    pub fn place(&self, face: &Embedding) -> Option<usize> {
        self.places.get(&address(face)).copied()
    }

    /// The name the named faces suggest for the face at `place`, and its score.
    pub fn suggestion(&self, place: usize) -> Option<&(String, f32)> {
        self.suggestions.get(place)?.as_ref()
    }
}

/// Faces in an order that puts look-alikes together: start anywhere, then always go to the closest face not yet placed.
fn nearest_chain(faces: &[Embedding]) -> Vec<Embedding> {
    let mut left: Vec<&Embedding> = faces.iter().skip(1).collect();
    let mut order: Vec<Embedding> = faces.first().cloned().into_iter().collect();
    while let Some(current) = order.last() {
        let likeness = |e: &Embedding| matching::cosine(current, e).unwrap_or(-1.0);
        let closest = left.iter().enumerate().map(|(i, e)| (i, likeness(e))).reduce(|best, x| if x.1 > best.1 { x } else { best });
        let Some((i, _)) = closest else { break };
        // (`remove` keeps the others in their order, so that of equally close faces the first one is next)
        order.push(left.remove(i).clone());
    }
    order
}

/// Put `input` in order, starting from what `last` worked out. The result is the same as without it.
pub(crate) fn arrange(input: &Input, last: &Order) -> Order {
    let people = People::new(&input.people, last);
    let changed: HashSet<usize> = people.changed.iter().copied().collect();
    let scored: Vec<Scored> = input
        .faces
        .par_iter()
        .map(|face| {
            let kept = last.place(face).and_then(|place| last.entries.get(place));
            kept.and_then(|kept| kept.after(face, &people, &changed, input)).unwrap_or_else(|| Entry::fresh(face, &people, input))
        })
        .collect();
    let compared = scored.iter().map(|s| s.compared).sum();
    // the faces a name is suggested for, the most certain first (of equally certain ones, as they came)
    let certainty = |i: &usize| scored.get(*i).and_then(|s| s.suggestion.as_ref()).map(|s| s.1);
    let mut first: Vec<usize> = (0..input.faces.len()).filter(|i| certainty(i).is_some()).collect();
    first.sort_by(|a, b| certainty(b).unwrap_or(f32::MIN).total_cmp(&certainty(a).unwrap_or(f32::MIN)));
    // then the others, look-alikes together: as the last run had them when the ones to put in that order came the same
    // (whatever comes after those does not matter to it)
    let rest: Vec<Embedding> = input.faces.iter().zip(&scored).filter(|(_, s)| s.suggestion.is_none()).map(|(e, _)| e.clone()).collect();
    let (near, far) = rest.split_at(rest.len().min(MAX_ARRANGED));
    let before = last.faces.iter().skip(last.suggested).take(last.near.len());
    let (mut rest, chained): (Vec<Embedding>, usize) =
        if same_faces(near, &last.near) { (before.cloned().collect(), 0) } else { (nearest_chain(near), near.len()) };
    rest.extend_from_slice(far);
    let at: HashMap<usize, usize> = input.faces.iter().enumerate().map(|(i, e)| (address(e), i)).collect();
    let suggested = first.len();
    let listed: Vec<usize> = first.into_iter().chain(rest.iter().filter_map(|e| at.get(&address(e)).copied())).collect();
    let mut order = Order { suggested, near: near.to_vec(), compared, chained, ..Order::default() };
    for (place, (face, scored)) in listed.iter().filter_map(|i| input.faces.get(*i).zip(scored.get(*i))).enumerate() {
        order.places.insert(address(face), place);
        order.faces.push(face.clone());
        order.suggestions.push(scored.suggestion.clone());
        order.entries.push(scored.entry.clone());
    }
    order.people = input.people.iter().map(|p| (p.key.clone(), p.faces.clone())).collect();
    order
}

/// The state of the library a run is for: the catalog's revision and the face index's generation.
pub(crate) type Stamp = (u64, u64);

/// The runs, one at a time, and what the last one worked out.
#[derive(Default)]
pub(crate) struct Jobs {
    last: Arc<Order>,
    /// What the last run that ended was for (it may have failed: then `last` is the one before).
    settled: Option<Stamp>,
    /// The last run that ended failed, so `last` is older than `settled`.
    failed: bool,
    running: Option<(Stamp, Receiver<Order>)>,
    /// How many runs have ended, so a frontend knows when to ask again.
    pub ended: u64,
    /// Tests hold a run back for as long as they keep this locked.
    #[cfg(test)]
    pub hold: Arc<std::sync::Mutex<()>>,
    /// Tests make the next run fail, as one whose thread could not be started does.
    #[cfg(test)]
    pub fail_next: bool,
}

impl Jobs {
    pub fn last(&self) -> &Order {
        &self.last
    }

    /// Whether what there is to know about the library at `stamp` is in [`Jobs::last`].
    pub fn is_settled(&self, stamp: Stamp) -> bool {
        self.settled == Some(stamp)
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Whether [`Jobs::last`] is from before the library's settled state, because the run for that state failed: its
    /// names may no longer exist.
    pub fn is_outdated(&self) -> bool {
        self.failed
    }

    /// Another library was opened: a run for the old one ends unheard.
    pub fn reset(&mut self) {
        *self = Jobs { ended: self.ended.wrapping_add(1), ..Jobs::default() };
    }

    /// Take in the run's result if it is there, or wait for it.
    pub fn take_in(&mut self, wait: bool) {
        let Some((stamp, result)) = &self.running else { return };
        let got = if wait { result.recv().map_err(|_| TryRecvError::Disconnected) } else { result.try_recv() };
        match got {
            Err(TryRecvError::Empty) => return,
            Ok(order) => {
                self.last = Arc::new(order);
                self.failed = false;
            }
            // the thread panicked: the same input would end the same way, so it is not tried again until something changes
            Err(TryRecvError::Disconnected) => {
                log::warn!("putting the unnamed faces in order failed");
                self.failed = true;
            }
        }
        self.settled = Some(*stamp);
        self.running = None;
        self.ended = self.ended.wrapping_add(1);
    }

    /// Start a run for the library at `stamp`.
    pub fn start(&mut self, stamp: Stamp, input: Input) {
        let (tx, rx) = channel();
        let last = self.last.clone();
        #[cfg(test)]
        let hold = self.hold.clone();
        let run = move || {
            #[cfg(test)]
            let _held = hold.lock();
            let started = std::time::Instant::now();
            let order = arrange(&input, &last);
            let (faces, took) = (order.faces.len(), started.elapsed());
            log::debug!(
                "{faces} unnamed faces put in order in {took:?}, {} compared with a person, {} put by likeness",
                order.compared,
                order.chained
            );
            let _ = tx.send(order);
        };
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next) {
            self.running = Some((stamp, rx));
            return;
        }
        // (when no thread can be started the sender goes with the closure, which reads as a run that failed)
        if let Err(e) = std::thread::Builder::new().name("face-order".into()).spawn(run) {
            log::warn!("could not start the thread that puts the unnamed faces in order: {e}");
        }
        self.running = Some((stamp, rx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A unit vector near axis `axis`, `lean` of the way to the next one.
    fn face(axis: usize, lean: f32) -> Embedding {
        let mut v = [0.0f32; 8];
        v[axis % 8] = 1.0 - lean;
        v[(axis + 1) % 8] = lean;
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        v.iter().map(|x| x / n).collect()
    }

    /// A unit vector that is a little like every axis and most like axis `n`: no two of these score the same.
    fn mixed(n: usize) -> Embedding {
        let v: Vec<f32> = (0..8).map(|i| 0.2 + ((n * 7 + i * 13) % 11) as f32 * 0.05 + if i == n % 8 { 1.0 } else { 0.0 }).collect();
        let len = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        v.iter().map(|x| x / len).collect()
    }

    fn person(name: &str, faces: &[&Embedding]) -> Person {
        Person { key: name.to_lowercase(), shown: name.into(), faces: faces.iter().map(|e| (*e).clone()).collect() }
    }

    fn input(people: Vec<Person>, faces: &[&Embedding]) -> Input {
        Input { people, faces: faces.iter().map(|e| (*e).clone()).collect(), threshold: 0.45, margin: 0.06 }
    }

    /// The order and the names of `input` after `last`, checked against working it out from nothing.
    fn after(last: &Order, input: &Input) -> Order {
        let order = arrange(input, last);
        let fresh = arrange(input, &Order::default());
        assert!(same_faces(&order.faces, &fresh.faces), "the order is the one a first run gives");
        assert_eq!(order.suggestions, fresh.suggestions);
        assert!(order.entries.iter().all(|e| e.top.len() <= KEPT), "what is kept for a face does not grow with the people");
        order
    }

    #[test]
    fn a_change_compares_only_what_it_touched_and_gives_what_a_first_run_gives() {
        let (ann, ann2, bob) = (face(0, 0.0), face(0, 0.1), face(3, 0.0));
        let unnamed: Vec<Embedding> = (0..20).map(|i| face(if i % 2 == 0 { 0 } else { 3 }, 0.01 * i as f32)).collect();
        let all: Vec<&Embedding> = unnamed.iter().collect();
        let first = after(&Order::default(), &input(vec![person("Ann", &[&ann]), person("Bob", &[&bob])], &all));
        assert_eq!(first.suggestions.iter().flatten().count(), 20, "everyone is like Ann or like Bob");
        // nothing changed
        let same = after(&first, &input(vec![person("Ann", &[&ann]), person("Bob", &[&bob])], &all));
        assert_eq!(same.compared, 0);
        // a face is named Ann: those that are left are compared with Ann, and not with Bob
        let named = after(&same, &input(vec![person("Ann", &[&ann, &unnamed[0]]), person("Bob", &[&bob])], &all[1..]));
        assert_eq!(named.compared, 19);
        // the scan finds a face: it alone is compared, with both
        let more: Vec<&Embedding> = all[1..].iter().copied().chain([&ann2]).collect();
        let found = after(&named, &input(vec![person("Ann", &[&ann, &unnamed[0]]), person("Bob", &[&bob])], &more));
        assert_eq!(found.compared, 2);
        // Bob is renamed: the new name is suggested where Bob was
        let renamed = after(&found, &input(vec![person("Ann", &[&ann, &unnamed[0]]), person("Robert", &[&bob])], &more));
        let place = renamed.place(&unnamed[1]).unwrap();
        assert_eq!(renamed.suggestion(place).map(|s| s.0.as_str()), Some("Robert"));
        // un-naming takes a face away from Ann
        after(&renamed, &input(vec![person("Ann", &[&ann]), person("Robert", &[&bob])], &all));
    }

    #[test]
    fn faces_with_a_suggested_name_come_first_the_most_certain_first_then_look_alikes_together() {
        let (ann, bob) = (face(0, 0.0), face(3, 0.0));
        let (near_ann, far_ann, near_bob) = (face(0, 0.02), face(0, 0.2), face(3, 0.05));
        // nobody named looks like these: two of a kind and one apart
        let (one, apart, other) = (face(5, 0.0), face(7, 0.0), face(5, 0.03));
        let people = vec![person("Ann", &[&ann]), person("Bob", &[&bob])];
        let order = after(&Order::default(), &input(people, &[&one, &far_ann, &apart, &near_bob, &other, &near_ann]));
        let listed = [&near_ann, &near_bob, &far_ann, &one, &other, &apart].map(|e| order.place(e));
        assert_eq!(listed, [Some(0), Some(1), Some(2), Some(3), Some(4), Some(5)]);
        assert_eq!(order.suggestions.iter().flatten().count(), 3);
    }

    #[test]
    fn a_face_past_the_ones_put_by_likeness_does_not_have_them_put_in_order_again() {
        let unnamed: Vec<Embedding> = (0..=MAX_ARRANGED).map(mixed).collect();
        let all: Vec<&Embedding> = unnamed.iter().collect();
        let first = arrange(&input(Vec::new(), &all[..MAX_ARRANGED]), &Order::default());
        assert_eq!(first.chained, MAX_ARRANGED);
        let one_more = after(&first, &input(Vec::new(), &all));
        assert_eq!(one_more.chained, 0);
        assert_eq!(one_more.place(&unnamed[MAX_ARRANGED]), Some(MAX_ARRANGED), "it is listed after them");
    }

    #[test]
    fn the_same_faces_in_another_order_are_put_as_a_first_run_puts_them() {
        let (one, apart, other) = (face(5, 0.0), face(7, 0.0), face(5, 0.03));
        let first = after(&Order::default(), &input(Vec::new(), &[&one, &apart, &other]));
        after(&first, &input(Vec::new(), &[&apart, &other, &one]));
    }

    #[test]
    fn with_many_people_a_naming_still_compares_each_face_with_that_person_alone() {
        let named: Vec<Embedding> = (0..8).map(mixed).collect();
        let unnamed: Vec<Embedding> = (8..40).map(mixed).collect();
        let people = |extra: Option<&Embedding>| -> Vec<Person> {
            let one = |i: usize| person(&format!("P{i}"), &named.get(i).into_iter().chain(extra.filter(|_| i == 0)).collect::<Vec<_>>());
            (0..8).map(one).collect()
        };
        let all: Vec<&Embedding> = unnamed.iter().collect();
        let first = after(&Order::default(), &input(people(None), &all));
        assert_eq!(first.compared, 32 * 8);
        let named_one = after(&first, &input(people(all.first().copied()), &all[1..]));
        assert!(named_one.compared < 2 * 31, "about one comparison a face, not one with each of the 8 people: {}", named_one.compared);
    }

    #[test]
    fn whatever_changes_between_runs_the_result_is_that_of_a_first_run() {
        let mut seed = 7u32;
        let mut pick = |n: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize % n.max(1)
        };
        let mut names: Vec<String> = (0..7).map(|i| format!("P{i}")).collect();
        let mut named: Vec<(usize, Embedding)> = (0..14).map(|i| (i % 7, mixed(i))).collect();
        let mut unnamed: Vec<Embedding> = (14..54).map(mixed).collect();
        let mut made = 54;
        let mut order = Order::default();
        let mut suggested = 0;
        for step in 0..80 {
            match pick(5) {
                0 if !unnamed.is_empty() => named.push((pick(7), unnamed.remove(pick(unnamed.len())))),
                1 if !named.is_empty() => unnamed.push(named.remove(pick(named.len())).1),
                2 => {
                    unnamed.push(mixed(made));
                    made += 1;
                }
                3 => names[pick(7)] = format!("Q{step}"),
                _ if !unnamed.is_empty() => drop(unnamed.remove(pick(unnamed.len()))),
                _ => {}
            }
            let people: Vec<Person> = (0..7)
                .map(|i| person(&names[i], &named.iter().filter(|(p, _)| *p == i).map(|(_, e)| e).collect::<Vec<_>>()))
                .filter(|p| !p.faces.is_empty())
                .collect();
            order = after(&order, &input(people, &unnamed.iter().collect::<Vec<_>>()));
            suggested += order.suggested;
        }
        assert!(suggested > 0, "some runs suggested a name");
    }

    #[test]
    fn faces_that_cannot_be_compared_are_still_listed() {
        let (good, short, nan): (Embedding, Embedding, Embedding) = (face(0, 0.0), Arc::from([1.0f32]), Arc::from([f32::NAN; 8]));
        let order = after(&Order::default(), &input(vec![person("Ann", &[&nan, &good])], &[&nan, &good, &short]));
        assert_eq!(order.faces.len(), 3);
        assert!(order.suggestion(order.place(&nan).unwrap()).is_none() && order.suggestion(order.place(&good).unwrap()).is_some());
        assert!(after(&order, &input(Vec::new(), &[])).faces.is_empty());
    }
}
