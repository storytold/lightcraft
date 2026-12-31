//! Budgeted More matching. Confirmations extend the gallery without repeating old comparisons.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lightcraft_faces::matching::{cosine, person_score};
use lightcraft_geom::Rect;
use rayon::prelude::*;

pub(crate) type Key = (u64, usize);

/// Most scored faces kept in order: a page lists up to 1000, and some of the best are someone else's.
const PUBLISHED: usize = 2000;
/// How many times the page's size in faces is checked against everyone else already named, best first: each check is a
/// pass over every named face in the library, so a person whose look-alikes are mostly someone else's gets a shorter
/// page. While none is kept, further ones are checked, so a page is not left empty while faces further down would do.
pub(crate) const RIVAL_CHECKS: usize = 4;

pub(crate) struct Face {
    pub key: Key,
    pub rect: Rect,
    pub view: Rect,
    pub embedding: Arc<[f32]>,
}

/// Keep spare matches so removing even a best example can promote the next one immediately.
/// `omitted_max` bounds discarded scores; it prevents stale low spares from being trusted
/// after several removals and additions have exhausted the original shortlist.
#[derive(Default)]
struct BestTwo {
    matches: Vec<(Key, f32)>,
    omitted_max: Option<f32>,
}

impl BestTwo {
    fn add(&mut self, key: Key, score: f32) {
        const KEEP: usize = 8;
        let index = self.matches.partition_point(|(_, other)| *other >= score);
        if index < KEEP {
            if self.matches.len() == KEEP
                && let Some((_, discarded)) = self.matches.pop()
            {
                self.omitted_max = Some(self.omitted_max.map_or(discarded, |old| old.max(discarded)));
            }
            self.matches.insert(index, (key, score));
        } else {
            self.omitted_max = Some(self.omitted_max.map_or(score, |old| old.max(score)));
        }
    }

    fn mean(&self, top: usize) -> Option<f32> {
        let count = top.clamp(1, lightcraft_faces::matching::MAX_TOP_FACES);
        let slice = self.matches.get(..self.matches.len().min(count))?;
        if slice.is_empty() {
            return None;
        }
        Some(slice.iter().map(|(_, s)| *s).sum::<f32>() / slice.len() as f32)
    }

    fn remove(&mut self, removed: &HashSet<Key>, top: usize) -> bool {
        let need = top.clamp(1, lightcraft_faces::matching::MAX_TOP_FACES) - 1;
        self.matches.retain(|(key, _)| !removed.contains(key));
        self.omitted_max.is_none_or(|bound| self.matches.get(need).is_some_and(|(_, score)| *score >= bound))
    }
}

struct Candidate {
    face: Face,
    best: BestTwo,
    compared: usize,
}

impl Candidate {
    fn compare(&mut self, example: &Face) {
        if let Some(score) = cosine(&self.face.embedding, &example.embedding) {
            self.best.add(example.key, score);
        }
        self.compared += 1;
    }
}

pub(crate) struct Suggestions {
    pub name: String,
    pub tag: String,
    pub top: usize,
    /// Whether the odd faces of the person and of everyone else are left out.
    pub skip_odd: bool,
    pub index_edits: u64,
    pub stamp: Option<(u64, u64)>,
    gallery: Vec<Face>,
    candidates: Vec<Candidate>,
    next: usize,
    // Best fully scored candidates so far, published between work slices.
    published: Vec<(Key, f32)>,
    published_next: usize,
    deferred: bool,
    /// Everyone else's named faces, by person.
    others: Vec<Vec<Arc<[f32]>>>,
    /// How alike a face and the person closest to it among `others` are, worked out once for a face as embedded then.
    rivals: HashMap<Key, (Arc<[f32]>, Option<f32>)>,
}

impl Suggestions {
    pub fn new(name: String, tag: String) -> Self {
        Self {
            name,
            tag,
            top: lightcraft_faces::matching::TOP_FACES,
            skip_odd: false,
            index_edits: 0,
            stamp: None,
            gallery: Vec::new(),
            candidates: Vec::new(),
            next: 0,
            published: Vec::new(),
            published_next: 0,
            deferred: false,
            others: Vec::new(),
            rivals: HashMap::new(),
        }
    }

    pub fn with_top(mut self, top: usize) -> Self {
        self.top = top.clamp(1, lightcraft_faces::matching::MAX_TOP_FACES);
        self
    }

    pub fn with_skip_odd(mut self, skip_odd: bool) -> Self {
        self.skip_odd = skip_odd;
        self
    }

    /// Everyone else's named faces. What was worked out against the old ones is forgotten when they changed; naming a
    /// face as this person does not change them.
    pub fn set_others(&mut self, others: Vec<Vec<Arc<[f32]>>>) {
        let same = |a: &[Arc<[f32]>], b: &[Arc<[f32]>]| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| Arc::ptr_eq(a, b));
        if others.len() != self.others.len() || !others.iter().zip(&self.others).all(|(a, b)| same(a, b)) {
            self.rivals.clear();
            self.others = others;
        }
    }

    /// The scored faces at or above `threshold`, best first, without the ones that do not look more like the person than
    /// like anyone else by `margin`. With a budget the answer stops at the first face not checked yet; the second value
    /// says whether every face it needed was checked.
    pub fn screened(&mut self, threshold: f32, margin: f32, limit: usize, budget: Option<Duration>) -> (Vec<(&Face, f32)>, bool) {
        let start = Instant::now();
        let top = self.top;
        let others: Vec<Vec<&[f32]>> = self.others.iter().map(|faces| faces.iter().map(|e| &e[..]).collect()).collect();
        let ranked: Vec<(usize, Key, f32)> = self
            .published
            .iter()
            .take_while(|(_, score)| *score >= threshold)
            .filter_map(|(key, score)| Some((self.candidates.binary_search_by_key(key, |c| c.face.key).ok()?, *key, *score)))
            .collect();
        let window = limit.saturating_mul(RIVAL_CHECKS);
        let (mut kept, mut looked_at, mut whole, mut worked) = (Vec::new(), 0, true, false);
        for batch in ranked.chunks(if budget.is_some() { 16 } else { 128 }) {
            if kept.len() >= limit || (looked_at >= window && !kept.is_empty()) {
                break;
            }
            let missing: Vec<(Key, Arc<[f32]>)> = batch
                .iter()
                .filter_map(|(index, key, _)| Some((*key, &self.candidates.get(*index)?.face.embedding)))
                .filter(|(key, e)| self.rivals.get(key).is_none_or(|(checked, _)| !Arc::ptr_eq(checked, e)))
                .map(|(key, e)| (key, e.clone()))
                .collect();
            if !missing.is_empty() {
                // (after one batch at least: a call that found the time gone would never get further)
                if worked && budget.is_some_and(|b| start.elapsed() >= b) {
                    whole = false;
                    break;
                }
                worked = true;
                self.rivals.par_extend(missing.into_par_iter().map(|(key, e)| {
                    let rival = others.iter().filter_map(|faces| person_score(&e, faces, top)).max_by(f32::total_cmp);
                    (key, (e, rival))
                }));
            }
            looked_at += batch.len();
            kept.extend(
                batch
                    .iter()
                    .filter(|(_, key, score)| !self.rivals.get(key).and_then(|(_, rival)| *rival).is_some_and(|rival| rival > *score - margin)),
            );
        }
        kept.truncate(limit);
        (kept.into_iter().filter_map(|(index, _, score)| Some((&self.candidates.get(index)?.face, score))).collect(), whole)
    }

    /// Removing an example only invalidates candidates whose shortlist no longer proves their best two.
    /// Keep the order of surviving examples so in-progress candidates can resume their cursor.
    pub fn refresh(&mut self, gallery: Vec<Face>, candidates: Vec<Face>, stamp: (u64, u64)) {
        self.refresh_with(gallery, candidates, stamp, false);
    }

    /// New scan results wait for the current cohort to finish. Removals and replacements
    /// still invalidate current faces immediately; incoming work cannot starve publication.
    pub fn refresh_incremental(&mut self, gallery: Vec<Face>, candidates: Vec<Face>, stamp: (u64, u64)) {
        self.refresh_with(gallery, candidates, stamp, true);
    }

    pub fn refresh_needed(&mut self, stamp: (u64, u64), synchronous: bool) -> bool {
        if !synchronous && !self.complete() && self.stamp.is_some_and(|old| old.0 == stamp.0 && old.1 != stamp.1) {
            self.deferred = true;
            return false;
        }
        self.stamp != Some(stamp) || (self.deferred && (self.complete() || synchronous))
    }

    fn refresh_with(&mut self, gallery: Vec<Face>, candidates: Vec<Face>, stamp: (u64, u64), incremental: bool) {
        let freeze_additions = incremental && self.stamp.is_some() && !self.complete();
        self.deferred = false;
        let mut examples: HashMap<_, _> = gallery.into_iter().map(|face| (face.key, face)).collect();
        let mut removed = HashSet::new();
        let mut retained_prefix = Vec::with_capacity(self.gallery.len().saturating_add(1));
        retained_prefix.push(0usize);
        let mut retained = Vec::with_capacity(self.gallery.len());
        for old in std::mem::take(&mut self.gallery) {
            if examples.get(&old.key).is_some_and(|new| same_face(&old, new)) {
                if let Some(new) = examples.remove(&old.key) {
                    retained.push(new);
                }
            } else {
                removed.insert(old.key);
            }
            retained_prefix.push(retained.len());
        }
        self.gallery = retained;
        let added = !examples.is_empty() && !freeze_additions;
        if !removed.is_empty() || added {
            // Published scores may predate a partially processed gallery extension.
            self.published.clear();
        }
        let mut added: Vec<_> = examples.into_values().collect();
        if freeze_additions && !added.is_empty() {
            self.deferred = true;
            added.clear();
        }
        added.sort_by_key(|face| face.key);
        self.gallery.extend(added);
        let mut previous: HashMap<_, _> = std::mem::take(&mut self.candidates).into_iter().map(|c| (c.face.key, c)).collect();
        let top = self.top;
        self.candidates = candidates
            .into_iter()
            .filter_map(|face| {
                if freeze_additions && !previous.contains_key(&face.key) {
                    self.deferred = true;
                    return None;
                }
                let old = previous
                    .remove(&face.key)
                    .filter(|old| same_face(&old.face, &face))
                    .and_then(|mut old| old.best.remove(&removed, top).then_some(old));
                Some(match old {
                    Some(old) => Candidate { face, compared: retained_prefix.get(old.compared).copied().unwrap_or(0), ..old },
                    None => Candidate { face, best: BestTwo::default(), compared: 0 },
                })
            })
            .collect();
        self.candidates.sort_by_key(|candidate| candidate.face.key);
        // A published tile must still be unnamed and represent the same face content.
        self.published.retain(|(key, _)| {
            self.candidates
                .binary_search_by_key(key, |candidate| candidate.face.key)
                .ok()
                .and_then(|i| self.candidates.get(i))
                .is_some_and(|c| c.compared > 0)
        });
        self.next = self.candidates.iter().position(|candidate| candidate.compared < self.gallery.len()).unwrap_or(self.candidates.len());
        self.stamp = Some(stamp);
        self.published_next = 0;
    }

    /// A cursor can yield between individual examples, even when a person has thousands of faces.
    pub fn step(&mut self, budget: Option<Duration>) {
        // Synchronous command clients can use every core to finish the remaining comparisons.
        let Some(budget) = budget else {
            self.candidates.par_iter_mut().for_each(|candidate| {
                for example in self.gallery.iter().skip(candidate.compared) {
                    candidate.compare(example);
                }
            });
            self.next = self.candidates.len();
            self.publish_progress();
            return;
        };
        let start = Instant::now();
        while !self.complete() {
            if start.elapsed() >= budget {
                break;
            }
            // Checking the clock for every dot product costs more than the best-two bookkeeping.
            // A small batch still yields inside a large gallery without paying that overhead per pair.
            for _ in 0..32 {
                if self.complete() {
                    break;
                }
                self.compare_next();
            }
        }
        self.publish_progress();
    }

    fn compare_next(&mut self) {
        let Some(candidate) = self.candidates.get_mut(self.next) else { return };
        if let Some(example) = self.gallery.get(candidate.compared) {
            candidate.compare(example);
        } else {
            self.next += 1;
        }
    }

    fn publish_progress(&mut self) {
        if self.next == self.published_next {
            return;
        }
        let mut scores: HashMap<_, _> = self.published.drain(..).collect();
        for candidate in self.candidates.get(self.published_next..self.next).unwrap_or_default() {
            if let Some(score) = candidate.best.mean(self.top) {
                scores.insert(candidate.face.key, score);
            }
        }
        self.published = scores.into_iter().collect();
        let order = |a: &(Key, f32), b: &(Key, f32)| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0));
        if self.published.len() > PUBLISHED {
            self.published.select_nth_unstable_by(PUBLISHED, order);
            self.published.truncate(PUBLISHED);
        }
        self.published.sort_by(order);
        self.published_next = self.next;
    }

    pub fn complete(&self) -> bool {
        self.next == self.candidates.len()
    }

    pub fn current_complete(&self) -> bool {
        self.complete() && !self.deferred
    }

    pub fn progress(&self) -> (usize, usize) {
        (self.next, self.candidates.len())
    }

    #[cfg(test)]
    pub fn results(&self, threshold: f32, limit: usize) -> Vec<(&Face, f32)> {
        self.published
            .iter()
            .filter(|(_, score)| *score >= threshold)
            .take(limit)
            .filter_map(|(key, score)| {
                let index = self.candidates.binary_search_by_key(key, |candidate| candidate.face.key).ok()?;
                Some((&self.candidates.get(index)?.face, *score))
            })
            .collect()
    }
}

fn same_face(a: &Face, b: &Face) -> bool {
    a.rect == b.rect && Arc::ptr_eq(&a.embedding, &b.embedding)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face(id: u64, embedding: Arc<[f32]>) -> Face {
        Face { key: (id, 0), rect: Rect { x0: 0.1, y0: 0.1, x1: 0.5, y1: 0.5 }, view: Rect { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 }, embedding }
    }

    #[test]
    fn live_scan_cannot_starve_a_cohort_or_hide_completed_suggestions() {
        let embedding: Arc<[f32]> = Arc::from([1.0, 0.0]);
        let gallery = || (0..100).map(|i| face(i, embedding.clone())).collect();
        let candidates = |count| (1000..1000 + count).map(|i| face(i, embedding.clone())).collect();
        let mut job = Suggestions::new("person".into(), "model".into());
        job.refresh_incremental(gallery(), candidates(10), (1, 1));
        let mut first_published = None;
        let mut completed = None;
        let mut count = 10;
        let mut rebuilds = 1;
        for frame in 1..=64 {
            count = 10 + frame * 5;
            if job.refresh_needed((1, frame + 1), false) {
                rebuilds += 1;
                job.refresh_incremental(gallery(), candidates(count), (1, frame + 1));
            }
            for _ in 0..64 {
                job.compare_next();
            }
            // Yield without doing more comparisons, just as the real frame budget does.
            job.step(Some(Duration::ZERO));
            if !job.results(0.5, 1000).is_empty() && first_published.is_none() {
                first_published = Some(frame);
            }
            if job.complete() {
                completed = Some(frame);
                break;
            }
        }
        assert!(first_published.is_some_and(|frame| frame <= 2), "publish fully scored faces before the full ranking finishes");
        assert!(completed.is_some_and(|frame| frame <= 16), "new arrivals must not extend the active cohort indefinitely");
        assert!(!job.current_complete(), "newly indexed faces still need their next pass");
        assert_eq!(rebuilds, 1);
        let stamp = (1, completed.unwrap() + 1);
        assert!(job.refresh_needed(stamp, false), "deferred faces must be picked up even if scanning now stops");
        job.refresh_incremental(gallery(), candidates(count), stamp);
        job.step(None);
        assert!(job.current_complete());
        assert_eq!(job.results(0.5, 1000).len(), count as usize);
        assert!(!job.refresh_needed(stamp, false));
    }

    #[test]
    fn synchronous_query_can_include_deferred_faces_before_the_active_pass_finishes() {
        let embedding: Arc<[f32]> = Arc::from([1.0, 0.0]);
        let mut job = Suggestions::new("person".into(), "model".into());
        job.refresh_incremental(vec![face(1, embedding.clone())], vec![face(10, embedding.clone())], (1, 1));
        job.refresh_incremental(vec![face(1, embedding.clone())], vec![face(10, embedding.clone()), face(11, embedding.clone())], (1, 2));
        assert_eq!(job.progress().1, 1, "the active cohort stays fixed");
        assert!(!job.refresh_needed((1, 2), false));
        assert!(job.refresh_needed((1, 2), true));
        job.refresh(vec![face(1, embedding.clone())], vec![face(10, embedding.clone()), face(11, embedding)], (1, 2));
        job.step(None);
        assert!(job.current_complete());
        assert_eq!(job.results(0.5, 1000).len(), 2);
    }

    #[test]
    fn budgeted_scores_equal_original_matching_and_keep_tie_order() {
        let gallery: Vec<Arc<[f32]>> = vec![Arc::from([1.0, 0.0]), Arc::from([0.8, 0.6]), Arc::from([0.6, 0.8])];
        let refs: Vec<_> = gallery.iter().map(|e| ("person", e.as_ref())).collect();
        let mut job = Suggestions::new("person".into(), "model".into());
        job.refresh(
            gallery.iter().enumerate().map(|(i, e)| face(i as u64, e.clone())).collect(),
            vec![face(10, Arc::from([0.0, 1.0])), face(9, Arc::from([0.0, 1.0]))],
            (1, 1),
        );
        job.step(Some(Duration::ZERO));
        assert!(!job.complete(), "zero work budget must yield with work remaining");
        assert!(job.results(-1.0, 100).is_empty(), "never publish an unscored face");
        job.compare_next();
        assert_eq!(job.candidates[0].compared, 1, "yielding is possible inside one gallery");
        job.step(None);
        let result = job.results(-1.0, 100);
        assert_eq!(result.iter().map(|(f, _)| f.key.0).collect::<Vec<_>>(), vec![9, 10]);
        assert_eq!(result[0].1, lightcraft_faces::matching::rank(&[0.0, 1.0], &refs)[0].score);
        assert_eq!(job.results(0.99, 100).len(), 0);
        assert_eq!(job.results(-1.0, 1).len(), 1);
    }

    #[test]
    fn confirmation_reuses_old_comparisons_and_removes_named_tiles_immediately() {
        let a: Arc<[f32]> = Arc::from([1.0, 0.0]);
        let b: Arc<[f32]> = Arc::from([0.8, 0.6]);
        let c: Arc<[f32]> = Arc::from([0.6, 0.8]);
        let mut job = Suggestions::new("person".into(), "model".into());
        job.refresh(vec![face(1, a.clone())], vec![face(2, b.clone()), face(3, c.clone())], (1, 1));
        job.step(None);
        // Newly confirmed example sorts before the old one: the cached gallery order must survive.
        job.refresh(vec![face(0, b.clone()), face(1, a.clone())], vec![face(3, c.clone())], (2, 1));
        assert_eq!(job.candidates[0].compared, 1);
        assert!(job.results(-1.0, 100).is_empty(), "only fully rescored faces may enter the new gallery ranking");
        job.compare_next();
        assert_eq!(job.candidates[0].compared, 2, "only the new example needed comparison");
        job.step(None);
        let refs = [("person", a.as_ref()), ("person", b.as_ref())];
        assert_eq!(job.results(-1.0, 100)[0].1, lightcraft_faces::matching::rank(&c, &refs)[0].score);
        // Undo removes an example; its saved score is dropped without recomputing the survivor.
        job.refresh(vec![face(1, a.clone())], vec![face(2, b), face(3, c.clone())], (3, 1));
        assert!(job.results(-1.0, 100).is_empty());
        assert_eq!(job.candidates.iter().find(|candidate| candidate.face.key.0 == 3).unwrap().compared, 1);
        assert_eq!(
            job.candidates.iter().find(|candidate| candidate.face.key.0 == 2).unwrap().compared,
            0,
            "the newly unnamed face needs its first match"
        );
        job.step(None);
        // A replacement embedding at the same photo/index is a different face.
        job.refresh(vec![face(1, a)], vec![face(3, Arc::from([0.0, 1.0]))], (4, 2));
        assert!(job.results(-1.0, 100).is_empty());
        assert_eq!(job.candidates[0].compared, 0);
    }

    /// A page made a slice at a time is the one made at once, also after faces are named in between.
    #[test]
    fn slices_end_with_the_same_page_as_one_call() {
        let mut seed = 7u32;
        let mut random = |near: usize| -> Arc<[f32]> {
            let v: Vec<f32> = (0..8)
                .map(|i| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 16) as f32 / 65536.0 + if i == near { 1.2 } else { 0.0 }
                })
                .collect();
            let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            v.iter().map(|x| x / n).collect()
        };
        let theirs: Vec<_> = (0..40).map(|_| random(0)).collect();
        let found: Vec<_> = (0..600).map(|i| random(i % 4)).collect();
        let others: Vec<Vec<_>> = (1..3).map(|p| (0..30).map(|_| random(p)).collect()).collect();
        let job = || Suggestions::new("person".into(), "model".into()).with_top(8);
        let gallery = |n: usize| theirs.iter().take(n).enumerate().map(|(i, e)| face(i as u64, e.clone())).collect::<Vec<_>>();
        let candidates = |from: usize| found.iter().enumerate().skip(from).map(|(i, e)| face(1000 + i as u64, e.clone())).collect::<Vec<_>>();
        let list = |v: &[(&Face, f32)]| v.iter().map(|(f, s)| (f.key, s.to_bits())).collect::<Vec<_>>();
        let mut sliced = job();
        for (step, (n, from, named)) in [(30, 0, 1), (40, 5, 1), (40, 5, 2), (25, 0, 0)].into_iter().enumerate() {
            let stamp = (step as u64, 1);
            let mut whole = job();
            whole.set_others(others[..named].to_vec());
            whole.refresh(gallery(n), candidates(from), stamp);
            whole.step(None);
            let (expected, done) = whole.screened(0.5, 0.02, 100, None);
            assert!(done && !expected.is_empty());
            let expected = list(&expected);
            sliced.set_others(others[..named].to_vec());
            sliced.refresh(gallery(n), candidates(from), stamp);
            let mut calls = 0;
            loop {
                calls += 1;
                assert!(calls < 100_000, "it ends");
                sliced.step(Some(Duration::from_micros(20)));
                let ready = sliced.complete();
                let (now, done) = sliced.screened(0.5, 0.02, 100, Some(Duration::from_micros(20)));
                if ready && done {
                    assert_eq!(list(&now), expected);
                    break;
                }
            }
        }
    }

    #[test]
    fn scanning_can_extend_an_in_progress_job_without_restarting_old_pairs() {
        let a: Arc<[f32]> = Arc::from([1.0, 0.0]);
        let b: Arc<[f32]> = Arc::from([0.8, 0.6]);
        let mut job = Suggestions::new("person".into(), "model".into());
        job.refresh(vec![face(1, a.clone()), face(2, b.clone())], vec![face(3, a.clone())], (1, 1));
        job.compare_next();
        job.refresh(vec![face(1, a.clone()), face(2, b.clone())], vec![face(3, a.clone()), face(4, b)], (1, 2));
        assert_eq!(job.candidates[0].compared, 1);
        assert_eq!(job.candidates[1].compared, 0);
        job.step(None);
        assert_eq!(job.results(-1.0, 100).len(), 2);
    }

    #[test]
    fn invalid_examples_match_reference_filtering_and_empty_galleries_finish() {
        let examples: Vec<Arc<[f32]>> = vec![Arc::from([f32::NAN, 0.0]), Arc::from([1.0]), Arc::from([0.8, 0.6])];
        let mut job = Suggestions::new("person".into(), "model".into());
        job.refresh(examples.iter().enumerate().map(|(i, e)| face(i as u64, e.clone())).collect(), vec![face(10, Arc::from([1.0, 0.0]))], (0, 0));
        job.step(None);
        let refs: Vec<_> = examples.iter().map(|e| ("person", e.as_ref())).collect();
        assert_eq!(job.results(-1.0, 100)[0].1, lightcraft_faces::matching::rank(&[1.0, 0.0], &refs)[0].score);
        job.refresh(Vec::new(), vec![face(10, Arc::from([1.0, 0.0]))], (1, 0));
        job.step(None);
        assert!(job.complete());
        assert!(job.results(-1.0, 100).is_empty());
    }

    #[test]
    fn retained_shortlists_match_reference_for_every_removal_subset_and_partial_cursor() {
        let examples: Vec<Arc<[f32]>> = (0..10)
            .map(|i| {
                let angle = i as f32 * 0.2;
                Arc::from([angle.cos(), angle.sin()])
            })
            .collect();
        let queries: Vec<Arc<[f32]>> = vec![Arc::from([1.0, 0.0]), Arc::from([0.0, 1.0]), Arc::from([0.8, 0.6])];
        for mask in 0..1024 {
            let mut job = Suggestions::new("person".into(), "model".into());
            let candidates = || queries.iter().enumerate().map(|(i, e)| face(100 + i as u64, e.clone())).collect();
            job.refresh(examples.iter().enumerate().map(|(i, e)| face(i as u64, e.clone())).collect(), candidates(), (1, 1));
            for _ in 0..mask % 40 {
                job.compare_next();
            }
            let keep: Vec<_> = examples.iter().enumerate().filter(|(i, _)| mask & (1 << i) == 0).collect();
            job.refresh(keep.iter().map(|(i, e)| face(*i as u64, (*e).clone())).collect(), candidates(), (2, 1));
            job.step(None);
            let refs: Vec<_> = keep.iter().map(|(_, e)| ("person", e.as_ref())).collect();
            let result = job.results(-2.0, 100);
            for (i, query) in queries.iter().enumerate() {
                let expected = lightcraft_faces::matching::rank(query, &refs).first().map(|r| r.score);
                let actual = result.iter().find(|(f, _)| f.key.0 == 100 + i as u64).map(|(_, score)| *score);
                assert_eq!(actual, expected, "removal mask {mask}, query {i}");
            }
        }
    }

    #[test]
    fn adding_low_spares_does_not_hide_better_discarded_examples_after_many_removals() {
        let mut best = BestTwo::default();
        for i in 0..10 {
            best.add((i, 0), 1.0 - i as f32 * 0.1);
        }
        assert!(best.remove(&(0..6).map(|i| (i, 0)).collect(), 2));
        best.add((20, 0), -0.5);
        assert!(!best.remove(&HashSet::from([(6, 0)]), 2), "discarded examples may outrank the new low spare; require a fresh score");
    }

    #[test]
    fn removal_reuses_scores_except_for_candidates_that_used_the_removed_face() {
        let a: Arc<[f32]> = Arc::from([1.0, 0.0]);
        let b: Arc<[f32]> = Arc::from([0.0, 1.0]);
        let c: Arc<[f32]> = Arc::from([0.8, 0.6]);
        let mut job = Suggestions::new("person".into(), "model".into());
        job.refresh(vec![face(1, a.clone()), face(2, b.clone()), face(3, c.clone())], vec![face(10, a.clone()), face(11, b.clone())], (1, 1));
        job.step(None);
        job.refresh(vec![face(1, a.clone()), face(3, c.clone())], vec![face(10, a.clone()), face(11, b.clone()), face(2, b.clone())], (2, 1));
        assert_eq!(
            job.candidates.iter().find(|c| c.face.key.0 == 10).unwrap().compared,
            2,
            "removing a non-contributing example costs no old comparisons"
        );
        assert_eq!(
            job.candidates.iter().find(|c| c.face.key.0 == 11).unwrap().compared,
            2,
            "a spare match replaces the removed best without rescoring"
        );
        job.step(None);
        let refs = [("person", a.as_ref()), ("person", c.as_ref())];
        for (f, score) in job.results(-1.0, 100) {
            assert_eq!(score, lightcraft_faces::matching::rank(&f.embedding, &refs)[0].score);
        }
        // Remove an unvisited example from an unfinished candidate; the prefix cursor follows
        // surviving examples, rather than skipping or comparing the same example twice.
        let mut job = Suggestions::new("person".into(), "model".into());
        job.refresh(vec![face(1, a.clone()), face(2, b.clone()), face(3, c.clone())], vec![face(10, a.clone())], (1, 1));
        job.compare_next();
        job.refresh(vec![face(1, a.clone()), face(3, c)], vec![face(10, a)], (2, 1));
        assert_eq!(job.candidates[0].compared, 1);
        job.step(None);
        assert_eq!(job.results(-1.0, 100)[0].1, 0.9);
    }

    #[test]
    fn removing_one_of_7000_faces_yields_and_rebuilds_scores_without_the_removed_example() {
        let ordinary: Arc<[f32]> = Arc::from([0.0, 1.0]);
        let removed: Arc<[f32]> = Arc::from([1.0, 0.0]);
        let gallery = || (0..6999).map(|id| face(id, ordinary.clone())).chain(std::iter::once(face(6999, removed.clone()))).collect();
        let mut job = Suggestions::new("person".into(), "model".into());
        job.refresh(gallery(), vec![face(10_000, removed.clone())], (1, 1));
        job.step(None);
        assert_eq!(job.results(-1.0, 100)[0].1, 0.5);
        // Removing an example invalidates the aggregate. No stale suggestion may survive.
        job.refresh((0..6999).map(|id| face(id, ordinary.clone())).collect(), vec![face(6999, removed.clone()), face(10_000, removed)], (2, 1));
        assert!(job.results(-1.0, 100).is_empty());
        job.step(Some(Duration::ZERO));
        assert!(!job.complete(), "a refresh must yield instead of scoring every candidate synchronously");
        job.compare_next();
        assert_eq!(job.candidates[0].compared, 1, "work can yield within a 7000-face gallery");
        job.step(None);
        let result = job.results(-1.0, 100);
        assert_eq!(result.len(), 2, "the removed face is unnamed again");
        assert!(result.iter().all(|(_, score)| *score == 0.0), "the removed example must not contribute to any score");
    }
}
