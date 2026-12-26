//! Memory pressure policy driven by caller-supplied observations.
//!
//! Decisions apply only to speculative work, cold caches and idle AI resources. Explicit jobs
//! continue, and callers retain resources used by active work. Callers also own sampling and
//! resource release. Without observations the default policy leaves existing budgets and
//! scheduling unchanged.

/// Severity, ordered from normal through critical pressure.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub enum Level {
    #[default]
    Normal,
    Warning,
    Critical,
}

/// Effective pressure and the one-shot requests produced by an observation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Decision {
    pub level: Level,
    /// Release cold caches on an increase in effective pressure.
    pub release_cold_caches: bool,
    /// Release idle AI resources on entry to critical pressure.
    pub release_idle_ai: bool,
}

impl Decision {
    /// Defer new speculative work for as long as effective pressure is elevated.
    pub fn defer_speculative_work(&self) -> bool {
        self.level != Level::Normal
    }
}

/// Tracks effective pressure and the first observation in a possible recovery.
/// The default policy starts at [`Level::Normal`].
#[derive(Debug, Default)]
pub struct Policy {
    level: Level,
    first_lower: Option<Level>,
}

impl Policy {
    /// Escalate immediately. After two consecutive observations below the effective level,
    /// recover to the higher of the two and start a fresh streak. An equal or higher observation
    /// ends a recovery streak. An unknown (`None`) observation ends it and holds the level.
    pub fn observe(&mut self, observation: Option<Level>) -> Decision {
        let previous = self.level;
        match observation {
            Some(level) if level < previous => match self.first_lower.take() {
                Some(first) => self.level = first.max(level),
                None => self.first_lower = Some(level),
            },
            Some(level) => {
                self.level = level;
                self.first_lower = None;
            }
            None => self.first_lower = None,
        }
        let escalated = self.level > previous;
        Decision { level: self.level, release_cold_caches: escalated, release_idle_ai: escalated && self.level == Level::Critical }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Decision,
        Level::{Critical, Normal, Warning},
        Policy,
    };

    #[test]
    fn escalation_releases_once_and_deferral_persists() {
        let mut policy = Policy::default();
        let initial = policy.observe(None);
        assert_eq!(initial, Decision { level: Normal, release_cold_caches: false, release_idle_ai: false });
        assert!(!initial.defer_speculative_work());

        assert_eq!(policy.observe(Some(Warning)), Decision { level: Warning, release_cold_caches: true, release_idle_ai: false });
        let repeated = policy.observe(Some(Warning));
        assert_eq!(repeated, Decision { level: Warning, release_cold_caches: false, release_idle_ai: false });
        assert!(repeated.defer_speculative_work());

        assert_eq!(policy.observe(Some(Normal)), repeated);
        assert_eq!(policy.observe(Some(Critical)), Decision { level: Critical, release_cold_caches: true, release_idle_ai: true });
        // Escalation discarded the pending recovery sample from warning.
        assert_eq!(policy.observe(Some(Normal)).level, Critical);
        let unknown = policy.observe(None);
        assert_eq!(unknown, Decision { level: Critical, release_cold_caches: false, release_idle_ai: false });
        assert!(unknown.defer_speculative_work());
        assert_eq!(policy.observe(Some(Critical)), unknown);
    }

    #[test]
    fn unknown_and_equal_observations_interrupt_recovery() {
        for interruption in [None, Some(Warning)] {
            let mut policy = Policy::default();
            assert_eq!(policy.observe(Some(Warning)).level, Warning);
            assert_eq!(policy.observe(Some(Normal)).level, Warning);
            assert_eq!(policy.observe(interruption).level, Warning);
            assert_eq!(policy.observe(Some(Normal)).level, Warning);

            let recovered = policy.observe(Some(Normal));
            assert_eq!(recovered, Decision { level: Normal, release_cold_caches: false, release_idle_ai: false });
            assert!(!recovered.defer_speculative_work());
        }
    }

    #[test]
    fn mixed_lower_observations_recover_to_the_higher_level() {
        for [first, second] in [[Normal, Warning], [Warning, Normal]] {
            let mut policy = Policy::default();
            assert_eq!(policy.observe(Some(Critical)), Decision { level: Critical, release_cold_caches: true, release_idle_ai: true });
            assert_eq!(policy.observe(Some(first)).level, Critical);

            let recovered = policy.observe(Some(second));
            assert_eq!(recovered, Decision { level: Warning, release_cold_caches: false, release_idle_ai: false });
            assert!(recovered.defer_speculative_work());
            assert_eq!(policy.observe(Some(Normal)).level, Warning);
            assert_eq!(policy.observe(Some(Normal)).level, Normal);
            assert!(policy.observe(Some(Critical)).release_idle_ai);
        }
    }
}
