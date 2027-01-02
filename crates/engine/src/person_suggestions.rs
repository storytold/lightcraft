//! Budgeted More matching. Confirmations extend the gallery without repeating old comparisons.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use lightcraft_faces::matching::{PersonScore, cosine};
use lightcraft_geom::Rect;
use rayon::prelude::*;

pub(crate) type Key = (u64, usize);

/// Most scored faces kept in order: a page lists up to 1000, and some of the best are someone else's.
const PUBLISHED: usize = 2000;
/// How many times the page's size in faces is checked against everyone else already named, best first: each check is a
/// pass over every named face in the library, so a person whose look-alikes are mostly someone else's gets a shorter
/// page. While none is kept, further ones are checked, so a page is not left empty while faces further down would do.
pub(crate) const RIVAL_CHECKS: usize = 4;
/// Past that many, the checks end only after a whole group of this many faces, so that the first face kept there does not
/// come alone. A slice of work is a part of a group: a page made in slices is the one made at once.
const RIVAL_GROUP: usize = 128;
/// Check the clock between small groups of comparisons in either matching phase.
const COMPARISONS_PER_TICK: usize = 32;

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
    /// Counts the changes of `others`: an answer in `rivals` from an earlier count is out of date.
    others_generation: u64,
    rivals: HashMap<Key, Rival>,
    rival_check: Option<RivalCheck>,
    screening_complete: bool,
}

/// How alike a face, as embedded then, and the person closest to it among everyone else are.
struct Rival {
    embedding: Arc<[f32]>,
    score: Option<f32>,
    others_generation: u64,
}

/// The in-flight check against the current rival gallery, including a partial score for one rival.
struct RivalCheck {
    key: Key,
    embedding: Arc<[f32]>,
    person: usize,
    face: usize,
    score: PersonScore,
    closest: Option<f32>,
}

impl RivalCheck {
    fn new(face: &Face, top: usize) -> Self {
        Self { key: face.key, embedding: face.embedding.clone(), person: 0, face: 0, score: PersonScore::new(top), closest: None }
    }

    fn answer(self, others_generation: u64) -> (Key, Rival) {
        (self.key, Rival { embedding: self.embedding, score: self.closest, others_generation })
    }

    fn step(&mut self, others: &[Vec<Arc<[f32]>>], top: usize) -> bool {
        let Some(faces) = others.get(self.person) else { return true };
        if let Some(face) = faces.get(self.face) {
            self.score.compare(&self.embedding, face);
            self.face += 1;
        } else {
            self.closest = self.closest.into_iter().chain(self.score.mean()).max_by(f32::total_cmp);
            self.score = PersonScore::new(top);
            self.person += 1;
            self.face = 0;
        }
        false
    }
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
            others_generation: 0,
            rivals: HashMap::new(),
            rival_check: None,
            screening_complete: false,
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

    /// Everyone else's named faces. What was worked out against the old ones is out of date when they changed, and used
    /// until it is worked out again, so a page does not lose its faces each time the scan embeds someone else's; naming
    /// a face as this person does not change them.
    pub fn set_others(&mut self, others: Vec<Vec<Arc<[f32]>>>) {
        let same = |a: &[Arc<[f32]>], b: &[Arc<[f32]>]| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| Arc::ptr_eq(a, b));
        if others.len() != self.others.len() || !others.iter().zip(&self.others).all(|(a, b)| same(a, b)) {
            self.others_generation = self.others_generation.wrapping_add(1);
            self.others = others;
            self.rival_check = None;
            self.screening_complete = false;
        }
    }

    /// How alike a scored face and the person closest to it among everyone else are, and whether that is up to date.
    /// `None`: never worked out for the face as it is embedded now.
    fn rival(&self, index: usize) -> Option<(Option<f32>, bool)> {
        if self.others.is_empty() {
            return Some((None, true));
        }
        let face = &self.candidates.get(index)?.face;
        let known = self.rivals.get(&face.key).filter(|r| Arc::ptr_eq(&r.embedding, &face.embedding))?;
        Some((known.score, known.others_generation == self.others_generation))
    }

    /// Screen ranked faces against the other people. A budgeted call can show earlier answers while rechecking them.
    /// The counts cover the current answers and the candidates still in scope for this page.
    pub fn screened(
        &mut self,
        threshold: f32,
        margin: f32,
        limit: usize,
        deadline: Option<Instant>,
        primary_worked: bool,
    ) -> (Vec<(&Face, f32)>, (usize, usize)) {
        // While primary matching is still running, allow one rival tick even when scoring has used the deadline.
        // Checked suggestions can then appear before the primary pass finishes.
        let mut allow_overrun = !primary_worked || !self.complete();
        let ranked: Vec<(usize, f32)> = self
            .published
            .iter()
            .take_while(|(_, score)| *score >= threshold)
            .filter_map(|(key, score)| Some((self.candidates.binary_search_by_key(key, |c| c.face.key).ok()?, *score)))
            .collect();
        let ahead = |rival: Option<f32>, score: f32| rival.is_none_or(|rival| rival <= score - margin);
        let window = limit.saturating_mul(RIVAL_CHECKS);
        let full = |kept: usize, looked_at: usize| kept >= limit || (looked_at >= window && looked_at.is_multiple_of(RIVAL_GROUP) && kept > 0);
        let (mut checked, mut kept) = (0, 0);
        let mut complete = true;
        'groups: for group in ranked.chunks(RIVAL_GROUP) {
            if full(kept, checked) {
                break;
            }
            if deadline.is_none() && !self.others.is_empty() {
                // Synchronous callers can score a whole group in parallel.
                let due: Vec<_> = group.iter().filter(|(index, _)| self.rival(*index).is_none_or(|(_, current)| !current)).collect();
                if !due.is_empty() {
                    let (top, others_generation) = (self.top, self.others_generation);
                    self.rivals.par_extend(due.into_par_iter().filter_map(|(index, _)| {
                        let face = &self.candidates.get(*index)?.face;
                        let mut check = RivalCheck::new(face, top);
                        while !check.step(&self.others, top) {}
                        Some(check.answer(others_generation))
                    }));
                }
            }
            for &(index, score) in group {
                if kept == limit {
                    break 'groups;
                }
                if let Some(deadline) = deadline
                    && self.rival(index).is_none_or(|(_, current)| !current)
                    && !self.check_rival(index, deadline, &mut allow_overrun)
                {
                    complete = false;
                    break 'groups;
                }
                checked += 1;
                kept += usize::from(self.rival(index).is_some_and(|(rival, _)| ahead(rival, score)));
            }
        }
        self.screening_complete = complete;
        if complete {
            self.rival_check = None;
        }
        let mut faces = Vec::new();
        for (looked_at, (index, score)) in ranked.iter().copied().enumerate() {
            if full(faces.len(), looked_at) {
                break;
            }
            let Some((rival, _)) = self.rival(index) else { continue };
            if ahead(rival, score)
                && let Some(candidate) = self.candidates.get(index)
            {
                faces.push((&candidate.face, score));
            }
        }
        (faces, (checked, if complete { checked } else { ranked.len() }))
    }

    fn check_rival(&mut self, index: usize, deadline: Instant, allow_overrun: &mut bool) -> bool {
        let Some(face) = self.candidates.get(index).map(|c| &c.face) else { return true };
        let mut check = self
            .rival_check
            .take()
            .filter(|check| check.key == face.key && Arc::ptr_eq(&check.embedding, &face.embedding))
            .unwrap_or_else(|| RivalCheck::new(face, self.top));
        // Allow the first batch granted by screened even at the deadline, then check the clock between batches.
        while *allow_overrun || Instant::now() < deadline {
            *allow_overrun = false;
            for _ in 0..COMPARISONS_PER_TICK {
                if check.step(&self.others, self.top) {
                    let (key, answer) = check.answer(self.others_generation);
                    self.rivals.insert(key, answer);
                    return true;
                }
            }
        }
        self.rival_check = Some(check);
        false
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

    /// Scan-only additions wait for both parts of the active pass. A catalog or embedding edit can still invalidate it.
    pub fn refresh_needed(&mut self, stamp: (u64, u64), synchronous: bool) -> bool {
        let finished = self.complete() && self.screening_complete;
        if !synchronous && !finished && self.stamp.is_some_and(|old| old.0 == stamp.0 && old.1 != stamp.1) {
            self.deferred = true;
            return false;
        }
        self.stamp != Some(stamp) || (self.deferred && (finished || synchronous))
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
        self.screening_complete = false;
    }

    /// A cursor can yield between individual examples, even when a person has thousands of faces.
    pub fn step(&mut self, deadline: Option<Instant>) -> bool {
        // Synchronous command clients can use every core to finish the remaining comparisons.
        let Some(deadline) = deadline else {
            self.candidates.par_iter_mut().for_each(|candidate| {
                for example in self.gallery.iter().skip(candidate.compared) {
                    candidate.compare(example);
                }
            });
            self.next = self.candidates.len();
            self.publish_progress();
            return true;
        };
        let mut worked = false;
        while !self.complete() && Instant::now() < deadline {
            worked = true;
            for _ in 0..COMPARISONS_PER_TICK {
                if self.complete() {
                    break;
                }
                self.compare_next();
            }
        }
        self.publish_progress();
        worked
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
    use std::time::Duration;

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
            job.step(Some(Instant::now()));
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
        job.screened(0.5, 0.02, 1000, None, false);
        assert!(job.refresh_needed(stamp, false), "deferred faces must be picked up even if scanning now stops");
        job.refresh_incremental(gallery(), candidates(count), stamp);
        job.step(None);
        assert!(job.current_complete());
        assert_eq!(job.results(0.5, 1000).len(), count as usize);
        job.screened(0.5, 0.02, 1000, None, false);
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
        job.step(Some(Instant::now()));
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

    #[test]
    fn rival_checks_share_expired_slices_and_resume_inside_one_rival() {
        let query: Arc<[f32]> = Arc::from([1.0, 0.0]);
        let far: Arc<[f32]> = Arc::from([0.0, 1.0]);
        let mut job = Suggestions::new("person".into(), "model".into());
        job.set_others(vec![vec![far; 256]]);
        job.refresh(vec![face(1, query.clone())], vec![face(2, query)], (1, 1));
        job.step(None);
        let (_, (done, total)) = job.screened(0.5, 0.02, 1, Some(Instant::now()), true);
        assert!(done < total);
        assert_eq!(job.rival_check.as_ref().unwrap().face, 0, "primary matching already used the slice");
        let (_, (done, total)) = job.screened(0.5, 0.02, 1, Some(Instant::now()), false);
        assert!(done < total);
        let first = job.rival_check.as_ref().unwrap().face;
        assert!((1..256).contains(&first));
        job.screened(0.5, 0.02, 1, Some(Instant::now()), false);
        assert!(job.rival_check.as_ref().unwrap().face > first, "the next slice resumes the comparison");
    }

    #[test]
    fn more_shows_checked_faces_before_primary_matching_finishes() {
        let own: Arc<[f32]> = Arc::from([1.0, 0.0]);
        let rival: Arc<[f32]> = Arc::from([0.0, 1.0]);
        let mut job = Suggestions::new("person".into(), "model".into());
        job.set_others(vec![vec![rival; 96]]);
        let gallery = (0..32).map(|id| face(id, own.clone())).collect();
        let candidates = (100..164).map(|id| face(id, own.clone())).collect();
        job.refresh(gallery, candidates, (1, 1));

        let shown = (0..64).any(|_| {
            // Simulate primary comparisons exhausting the deadline, then publish their scores as step does.
            for _ in 0..COMPARISONS_PER_TICK {
                job.compare_next();
            }
            let deadline = Some(Instant::now());
            job.step(deadline);
            let scoring = !job.complete();
            let (listed, _) = job.screened(0.5, 0.02, 1000, deadline, true);
            scoring && !listed.is_empty()
        });
        assert!(shown, "a checked face should appear while there are still candidates to score");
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
            let (expected, (done, total)) = whole.screened(0.5, 0.02, 100, None, false);
            assert!(done == total && !expected.is_empty());
            let expected = list(&expected);
            sliced.set_others(others[..named].to_vec());
            sliced.refresh(gallery(n), candidates(from), stamp);
            let mut calls = 0;
            loop {
                calls += 1;
                assert!(calls < 100_000, "it ends");
                let deadline = Some(Instant::now() + Duration::from_micros(20));
                let worked = sliced.step(deadline);
                let ready = sliced.complete();
                let (now, (done, total)) = sliced.screened(0.5, 0.02, 100, deadline, worked);
                if ready && done == total {
                    assert_eq!(list(&now), expected);
                    break;
                }
            }
        }
    }

    /// While the scan embeds the faces of other people, the faces already on the page stay there until they are checked
    /// again, and the new answers count once they are.
    #[test]
    fn someone_elses_new_faces_do_not_empty_the_page_while_it_is_checked_again() {
        let at = |angle: f32| -> Arc<[f32]> { Arc::from([angle.cos(), angle.sin()]) };
        // 400 faces ever less like the person, whose own face is at 0
        let mut job = Suggestions::new("person".into(), "model".into());
        let far = at(2.0);
        job.set_others(vec![vec![far.clone()]]);
        let found: Vec<Face> = (0..400).map(|i| face(1000 + i, at(i as f32 * 0.001))).collect();
        let again = || found.iter().map(|f| face(f.key.0, f.embedding.clone())).collect::<Vec<_>>();
        let own = at(0.0);
        job.refresh_incremental(vec![face(1, own.clone())], again(), (1, 1));
        job.step(None);
        assert_eq!(job.screened(0.5, 0.02, 1000, None, false).0.len(), 400);
        let short = || Some(Instant::now());
        let mut others = vec![far];
        let close_frame = 20;
        // Each of these faraway additions starts a renewal without changing which faces should appear.
        for frame in 2..close_frame {
            others.push(at(2.0 + frame as f32 * 0.01));
            job.set_others(vec![others.clone()]);
            job.refresh_incremental(vec![face(1, own.clone())], again(), (1, frame));
            let worked = job.step(short());
            let (listed, (done, total)) = job.screened(0.5, 0.02, 1000, short(), worked);
            assert_eq!(listed.len(), 400, "frame {frame}: the faces on the page stay");
            assert!(done < total, "they still have to be checked again");
        }
        assert_eq!(job.screened(0.5, 0.02, 1000, None, false).0.len(), 400);

        // The close face arrives early in the sustained scan. Faraway additions keep coming while the last tiles are
        // still waiting for their check. Take new snapshots by the same rule as faces.person.
        let close = vec![at(0.4)];
        let mut last_stamp = (1, close_frame - 1);
        let mut removed_tail = false;
        let mut before = 400;
        for frame in close_frame..close_frame + 2 * found.len() as u64 {
            last_stamp = (1, frame);
            others.push(at(2.2));
            if job.refresh_needed(last_stamp, false) {
                job.set_others(vec![others.clone(), close.clone()]);
                job.refresh_incremental(vec![face(1, own.clone())], again(), last_stamp);
            }
            let current = job.current_complete();
            let (listed, (done, total)) = job.screened(0.5, 0.02, 1000, short(), false);
            if frame == close_frame {
                assert_eq!(listed.len(), 400, "earlier answers stay visible during renewal");
                assert!(done < total);
            }
            assert!(listed.len() <= before, "frame {frame}: rechecked faces stay out");
            before = listed.len();
            assert!(listed.iter().any(|(f, _)| f.key.0 == 1000), "the best face stays visible");
            if !listed.iter().any(|(f, _)| f.key.0 == 1399) {
                assert!(!current || done < total, "there is still a newer scan generation to check");
                removed_tail = true;
                break;
            }
        }
        assert!(removed_tail, "the last face is rechecked while unrelated faces keep arriving");
        assert!(job.refresh_needed(last_stamp, false));
        job.set_others(vec![others, close]);
        job.refresh_incremental(vec![face(1, own.clone())], again(), last_stamp);
        assert!(job.current_complete());
        let after: Vec<Key> = (0..10_000)
            .find_map(|_| {
                let (listed, (done, total)) = job.screened(0.5, 0.02, 1000, short(), false);
                assert!(listed.len() <= before, "rechecked faces stay out after the scan stops");
                before = listed.len();
                (done == total).then(|| listed.iter().map(|(f, _)| f.key).collect())
            })
            .expect("the latest basis finishes after the scan stops");
        let mut afresh = Suggestions::new("person".into(), "model".into());
        afresh.set_others(job.others.clone());
        afresh.refresh(vec![face(1, own)], again(), (1, 1));
        afresh.step(None);
        let expected: Vec<Key> = afresh.screened(0.5, 0.02, 1000, None, false).0.iter().map(|(f, _)| f.key).collect();
        assert!(!after.is_empty() && after.len() < 400);
        assert_eq!(after, expected);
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
        job.step(Some(Instant::now()));
        assert!(!job.complete(), "a refresh must yield instead of scoring every candidate synchronously");
        job.compare_next();
        assert_eq!(job.candidates[0].compared, 1, "work can yield within a 7000-face gallery");
        job.step(None);
        let result = job.results(-1.0, 100);
        assert_eq!(result.len(), 2, "the removed face is unnamed again");
        assert!(result.iter().all(|(_, score)| *score == 0.0), "the removed example must not contribute to any score");
    }
}
