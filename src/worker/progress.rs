//! Host-only, content-free phases for Slack. Tool arguments, source names and
//! model reasoning cannot become a status label.
use crate::plan::{PlanSnapshot, PlanStatus, PlanTask};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ProgressPhase {
    #[default]
    Starting,
    Reviewing,
    Researching,
    Preparing,
    #[allow(
        dead_code,
        reason = "only emitted by an actual independent review adapter"
    )]
    IndependentReview,
    /// A bounded `wait` inside one turn. The label never carries the duration.
    Waiting,
    /// One image request. The label never carries the prompt.
    Drawing,
    Writing,
}

impl ProgressPhase {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Starting => "is working…",
            Self::Reviewing => "is reviewing the question and evidence…",
            Self::Researching => "is checking sources…",
            Self::Preparing => "is preparing the requested change…",
            Self::IndependentReview => "is running an independent review…",
            Self::Waiting => "is waiting before checking again…",
            Self::Drawing => "is generating the picture…",
            Self::Writing => "is writing the answer…",
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Progress {
    pub phase: ProgressPhase,
    reads: u8,
    preparation: bool,
    independent_review: bool,
}

impl Progress {
    pub fn observe(&mut self, phase: ProgressPhase) -> bool {
        let previous = *self;
        self.phase = phase;
        match phase {
            ProgressPhase::Researching => self.reads = self.reads.saturating_add(1).min(2),
            ProgressPhase::Preparing => self.preparation = true,
            ProgressPhase::IndependentReview => self.independent_review = true,
            _ => (),
        }
        *self != previous
    }

    pub fn checklist(self) -> Option<PlanSnapshot> {
        if self.reads < 2 && !self.preparation && !self.independent_review {
            return None;
        }
        use PlanStatus::*;
        use ProgressPhase::*;
        let mut tasks = vec![task("request", "Review the request", Complete)];
        let reviewing = self.phase == Reviewing;
        if self.reads > 0 {
            tasks.push(task(
                "sources",
                "Check available sources",
                if self.phase == Researching
                    || (reviewing && !self.preparation && !self.independent_review)
                {
                    InProgress
                } else {
                    Complete
                },
            ));
        }
        if self.preparation {
            tasks.push(task(
                "preparation",
                "Prepare the requested change",
                if self.phase == Preparing || (reviewing && !self.independent_review) {
                    InProgress
                } else {
                    Complete
                },
            ));
        }
        if self.independent_review {
            tasks.push(task(
                "review",
                "Run an independent review",
                if self.phase == IndependentReview || reviewing {
                    InProgress
                } else {
                    Complete
                },
            ));
        }
        tasks.push(task(
            "response",
            "Prepare the response",
            if self.phase == Writing {
                InProgress
            } else {
                Pending
            },
        ));
        Some(PlanSnapshot {
            title: "Work progress".into(),
            tasks,
        })
    }
}

fn task(id: &str, title: &str, status: PlanStatus) -> PlanTask {
    PlanTask {
        id: format!("hoot_host_{id}"),
        title: title.into(),
        status,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_observed_multistep_work_gets_a_checklist() {
        let mut work = Progress::default();
        work.observe(ProgressPhase::Reviewing);
        work.observe(ProgressPhase::Researching);
        work.observe(ProgressPhase::Writing);
        assert!(work.checklist().is_none());
        work.observe(ProgressPhase::Researching);
        let research = work.checklist().unwrap();
        assert_eq!(research.tasks[1].status, PlanStatus::InProgress);
        assert_eq!(research.tasks[1].title, "Check available sources");
        work.observe(ProgressPhase::IndependentReview);
        let review = work.checklist().unwrap();
        assert_eq!(review.tasks[1].status, PlanStatus::Complete);
        assert_eq!(review.tasks[2].status, PlanStatus::InProgress);
        work.observe(ProgressPhase::Writing);
        let writing = work.checklist().unwrap();
        assert_eq!(writing.tasks[2].status, PlanStatus::Complete);
        assert_eq!(writing.tasks[3].status, PlanStatus::InProgress);
    }

    #[test]
    fn a_wait_shows_a_fixed_label_and_adds_no_checklist_step() {
        let mut work = Progress::default();
        work.observe(ProgressPhase::Reviewing);
        assert!(work.observe(ProgressPhase::Waiting));
        assert_eq!(work.phase.label(), "is waiting before checking again…");
        assert!(work.checklist().is_none());
        work.observe(ProgressPhase::Researching);
        work.observe(ProgressPhase::Researching);
        let before = work.checklist().unwrap().tasks.len();
        work.observe(ProgressPhase::Waiting);
        assert_eq!(work.checklist().unwrap().tasks.len(), before);
    }
}
