//! Background Implementer: a coding run that works in its own sandbox while
//! the thread goes on, reports progress, and takes steering and stop from the
//! person who started it.
pub(crate) mod jobs;
// pin and recheck run at admission and dispatch once Slack starts jobs.
#[allow(dead_code)]
pub(crate) mod model;
