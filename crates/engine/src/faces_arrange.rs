//! Putting the unnamed faces in order on a thread of its own: look-alikes next to each other, and the name the named
//! faces suggest for each (`faces.unnamed`).
//!
//! Both are passes over pairs of faces, so the session never waits for them unless a command asks it to. [`arrange`]
//! takes what the last run worked out and reuses its comparisons with the named people, redoing only those that changed: a
//! naming changes one person's faces, so the unnamed faces are compared with that person again and with nobody else. The
//! look-alike order is worked out again in full whenever the set of faces changes.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use lightcraft_faces::matching;

/// Most faces put in order of likeness (the order is a pass over every pair of them). Matches `faces.unnamed`'s limit.
pub(crate) const MAX_ARRANGED: usize = 3000;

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
    /// The unnamed faces, at most [`MAX_ARRANGED`].
    pub faces: Vec<Embedding>,
    pub threshold: f32,
    pub margin: f32,
    pub top: usize,
}

/// A person's faces, and the score of each face of an [`Order`] against them.
struct Scores {
    faces: Vec<Embedding>,
    by_place: Vec<Option<f32>>,
}

/// What a run worked out: the faces in order, a name for some, and the scores the next run starts from.
#[derive(Default)]
pub(crate) struct Order {
    faces: Vec<Embedding>,
    places: HashMap<usize, usize>,
    suggestions: Vec<Option<(String, f32)>>,
    people: HashMap<String, Scores>,
    /// How many times an unnamed face was compared with a person for this.
    compared: usize,
    /// How many of a person's best matching faces the scores in `people` averaged.
    top: usize,
}

impl Order {
    pub fn place(&self, face: &Embedding) -> Option<usize> {
        self.places.get(&address(face)).copied()
    }

    /// The name the named faces suggest for the face at `place`, and its score.
    pub fn suggestion(&self, place: usize) -> Option<&(String, f32)> {
        self.suggestions.get(place)?.as_ref()
    }

    /// An older order can keep its suggestions only while every exemplar it scored is still
    /// in the gallery. Count repeated embeddings too: ignoring one of two identical boxes
    /// changes its weight in the comparison.
    pub fn keeps_exemplars(&self, people: &[Person]) -> bool {
        let mut current = HashMap::new();
        for person in people {
            for face in &person.faces {
                *current.entry((person.key.as_str(), address(face))).or_insert(0usize) += 1;
            }
        }
        for (name, scores) in &self.people {
            for face in &scores.faces {
                let Some(count) = current.get_mut(&(name.as_str(), address(face))).filter(|count| **count > 0) else {
                    return false;
                };
                *count -= 1;
            }
        }
        true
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
    let same = input.faces.len() == last.faces.len() && input.faces.iter().all(|e| last.place(e).is_some());
    let faces = if same { last.faces.clone() } else { nearest_chain(&input.faces) };
    let was: Vec<Option<usize>> = faces.iter().map(|e| last.place(e)).collect();
    let mut compared = 0;
    let mut people = HashMap::with_capacity(input.people.len());
    for person in &input.people {
        let known = last.people.get(&person.key).filter(|k| last.top == input.top && same_faces(&k.faces, &person.faces));
        let gallery: Vec<&[f32]> = person.faces.iter().map(|e| &e[..]).collect();
        let scored: Vec<(Option<f32>, bool)> = faces
            .iter()
            .zip(&was)
            .map(|(face, was)| match known.zip(*was).and_then(|(known, place)| known.by_place.get(place)) {
                Some(score) => (*score, false),
                None => (matching::person_score(face, &gallery, input.top), true),
            })
            .collect();
        compared += scored.iter().filter(|(_, fresh)| *fresh).count();
        let by_place = scored.into_iter().map(|(score, _)| score).collect();
        people.insert(person.key.clone(), Scores { faces: person.faces.clone(), by_place });
    }
    let suggestions = (0..faces.len()).map(|place| suggest(input, &people, place)).collect();
    let places = faces.iter().enumerate().map(|(place, e)| (address(e), place)).collect();
    Order { faces, places, suggestions, people, compared, top: input.top }
}

/// The name for the face at `place`, when its best person passes the bars ([`matching::suggest`]).
fn suggest(input: &Input, people: &HashMap<String, Scores>, place: usize) -> Option<(String, f32)> {
    let mut ranked: Vec<(f32, &str)> =
        input.people.iter().filter_map(|p| Some(((*people.get(&p.key)?.by_place.get(place)?)?, p.shown.as_str()))).collect();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(b.1)));
    let best: Vec<matching::Ranked> =
        ranked.into_iter().take(2).map(|(score, name)| matching::Ranked { name: name.to_string(), score, faces: 0 }).collect();
    matching::suggest(&best, input.threshold, input.margin).map(|s| (s.name, s.score))
}

/// The state a run is for: the catalog's revision, the face index's generation and which faces were asked for.
pub(crate) type Stamp = (u64, u64, u64, usize);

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
            log::debug!("{} unnamed faces put in order in {:?}, {} compared with a person", order.faces.len(), started.elapsed(), order.compared);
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

    fn person(name: &str, faces: &[&Embedding]) -> Person {
        Person { key: name.to_lowercase(), shown: name.into(), faces: faces.iter().map(|e| (*e).clone()).collect() }
    }

    fn input(people: Vec<Person>, faces: &[&Embedding]) -> Input {
        Input { people, faces: faces.iter().map(|e| (*e).clone()).collect(), threshold: 0.45, margin: 0.06, top: matching::TOP_FACES }
    }

    /// The order and the names of `input` after `last`, checked against working it out from nothing.
    fn after(last: &Order, input: &Input) -> Order {
        let order = arrange(input, last);
        let fresh = arrange(input, &Order::default());
        assert!(same_faces(&order.faces, &fresh.faces), "the order is the one a first run gives");
        assert_eq!(order.suggestions, fresh.suggestions);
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
    fn faces_that_cannot_be_compared_are_still_listed() {
        let (good, short, nan): (Embedding, Embedding, Embedding) = (face(0, 0.0), Arc::from([1.0f32]), Arc::from([f32::NAN; 8]));
        let order = after(&Order::default(), &input(vec![person("Ann", &[&nan, &good])], &[&nan, &good, &short]));
        assert_eq!(order.faces.len(), 3);
        assert!(order.suggestion(order.place(&nan).unwrap()).is_none() && order.suggestion(order.place(&good).unwrap()).is_some());
        assert!(after(&order, &input(Vec::new(), &[])).faces.is_empty());
    }
}
