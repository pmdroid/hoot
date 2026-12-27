//! Background Implementer: a coding run that works in its own sandbox while
//! the thread goes on, reports progress, and takes steering and stop from the
//! person who started it.
pub(crate) mod controls;
pub(crate) mod gate;
pub(crate) mod jobs;
pub(crate) mod model;
pub(crate) mod progress;
pub(crate) mod run;
pub(crate) mod summary;
