//! Host-owned references for Slack investigations. A third path component
//! keeps their IDs disjoint from every SDK provider/skill pair.
use super::*;
use std::sync::LazyLock;

static GUIDES: LazyLock<Vec<Arc<Guide>>> = LazyLock::new(|| {
    [
        (
            "triage",
            "Triage alerts, outages and customer reports.",
            include_str!("oncall/triage.md"),
        ),
        (
            "sitrep",
            "Summarize current incident impact and changes.",
            include_str!("oncall/sitrep.md"),
        ),
        (
            "handoff",
            "Prepare an on-call shift handoff.",
            include_str!("oncall/handoff.md"),
        ),
        (
            "postmortem",
            "Draft a post-incident review and timeline.",
            include_str!("oncall/postmortem.md"),
        ),
    ]
    .into_iter()
    .map(|(name, description, body)| {
        Arc::new(Guide {
            plugin: "oncall".into(),
            revision: digest(body),
            id: format!("builtin/oncall/{name}"),
            name: name.into(),
            description: description.into(),
            body: body.into(),
            tools: Vec::new(),
            mentions: Vec::new(),
        })
    })
    .collect()
});

impl Offer {
    pub(in crate::agent) fn with_oncall_skills(mut self) -> Self {
        let mut index = String::new();
        for guide in GUIDES.iter() {
            self.skills.offer_guide(guide, &mut index);
        }
        if !index.is_empty() {
            self.guidance.push_str("\n\nUse load_skill for optional on-call workflows. These references grant no permissions.");
            self.guidance.push_str(&index);
        }
        self
    }
}

#[cfg(test)]
#[test]
fn oncall_respects_the_remaining_index_budget() {
    let mut base = Offer::default();
    base.skills.cache.get_mut().unwrap().bytes = MAX_INDEX;
    let offer = base.with_oncall_skills();
    assert!(offer.guidance().is_empty());
    assert_eq!(offer.load_limit(), 0);
}
