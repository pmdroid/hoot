use super::{controls, jobs};
use crate::App;
use crate::plan::{PlanStatus, PlanTask};
use crate::sandbox::shell::ShellState;
use std::time::Duration;
use tokio::sync::watch;

fn task(id: &str, title: &str, status: PlanStatus) -> PlanTask {
    PlanTask {
        id: id.into(),
        title: title.into(),
        status,
    }
}

pub(super) fn tasks(status: &jobs::Status) -> Vec<PlanTask> {
    use PlanStatus::*;
    if let Ok(steps) = serde_json::from_str::<Vec<PlanTask>>(&status.note) {
        return steps;
    }
    let (title, state) = match status.state {
        jobs::State::Queued => ("Start the sandbox", Pending),
        jobs::State::Blocked => ("Waiting to continue", InProgress),
        _ if status.note == "Waiting for this thread's sandbox" => {
            ("Waiting for this thread's sandbox", InProgress)
        }
        _ => ("Starting the sandbox", InProgress),
    };
    vec![
        task("accepted", "Request queued", Complete),
        task("sandbox", title, state),
    ]
}

pub(crate) fn note(status: &jobs::Status) -> String {
    serde_json::from_str::<Vec<PlanTask>>(&status.note)
        .ok()
        .and_then(|mut tasks| tasks.pop())
        .map_or_else(|| status.note.clone(), |step| step.title)
}

pub(super) struct Progress(watch::Sender<Vec<PlanTask>>);

impl Progress {
    pub fn new() -> Self {
        Self(
            watch::channel(vec![
                task("sandbox", "Sandbox started", PlanStatus::Complete),
                task("review", "Reviewing the request", PlanStatus::InProgress),
            ])
            .0,
        )
    }

    pub fn start(&self, number: i32, title: &'static str) {
        self.0.send_modify(|steps| {
            steps.retain(|s| s.status != PlanStatus::InProgress);
            steps.push(task(
                &format!("tool_{number}"),
                title,
                PlanStatus::InProgress,
            ));
        });
    }

    pub fn finish(&self, title: &'static str, success: bool) {
        self.0.send_modify(|steps| {
            let Some(current) = steps.last_mut() else {
                return;
            };
            current.title = title.into();
            current.status = if success {
                PlanStatus::Complete
            } else {
                PlanStatus::Error
            };
            if steps.len() > 3 {
                steps.remove(0);
            }
            steps.push(task("review", "Reviewing results", PlanStatus::InProgress));
        });
    }

    pub fn command(&self, state: &ShellState) {
        match state {
            ShellState::Running => self.finish("Started a background command", true),
            ShellState::Completed { .. } => self.finish("Command completed", true),
            ShellState::TimedOut => self.finish("Command timed out", false),
            _ => self.finish("Command failed or could not be confirmed", false),
        }
    }

    pub async fn follow(&self, app: &App, lease: &jobs::Lease) -> ! {
        let mut rx = self.0.subscribe();
        rx.mark_changed();
        let gap = Duration::from_secs(2);
        let mut delay = gap;
        loop {
            tokio::time::sleep(delay).await;
            let _ = rx.changed().await;
            let Ok(note) = serde_json::to_string(&*rx.borrow_and_update()) else {
                continue;
            };
            if jobs::report(app, lease, jobs::Activity::Working, &note)
                .await
                .is_err()
            {
                continue;
            }
            delay = controls::refresh(app, lease.id).await.max(gap);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_three_recent_outcomes_and_one_current_step() {
        let progress = Progress::new();
        for i in 1..=4 {
            progress.start(i, "Editing workspace files");
            progress.finish("File edits applied", true);
        }
        progress.start(5, "Running a command");
        progress.command(&ShellState::Failed {
            exit_code: Some(3),
            signal: None,
            reason: Some("private output".into()),
        });
        progress.start(6, "Inspecting an image");
        let steps = progress.0.borrow();
        assert_eq!(steps.len(), 4);
        assert_eq!(steps[0].id, "tool_3");
        assert_eq!(steps[1].status, PlanStatus::Complete);
        assert_eq!(steps[2].status, PlanStatus::Error);
        assert_eq!(steps[3].status, PlanStatus::InProgress);
        assert_eq!(steps[3].title, "Inspecting an image");
        let note = serde_json::to_string(&*steps).unwrap();
        assert!(note.len() <= jobs::MAX_NOTE_BYTES);
        assert!(!note.contains("private output"));
    }
}
