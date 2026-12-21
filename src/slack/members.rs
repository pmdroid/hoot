//! A short memory of members Slack reported as eligible, for dashboard
//! requests that only read. Every check that lets someone change, approve,
//! sign in or run a request asks Slack directly and never reads this.
use std::{collections::HashMap, sync::Mutex, time::Duration};

use tokio::time::Instant;

use crate::Member;

/// No longer than the window the audience check already documents for admins.
pub(crate) const TTL: Duration = Duration::from_secs(30);
/// Far above the number of people who use one workspace's dashboard at once.
const CAPACITY: usize = 512;

/// Keyed by workspace and member. Holds eligible members only: an ineligible
/// answer or a failed lookup is never kept and removes what was kept.
#[derive(Default)]
pub struct Members(Mutex<HashMap<(String, String), (Instant, Member)>>);

impl Members {
    /// The member if Slack reported them eligible within [`TTL`].
    pub(crate) fn recent(&self, team: &str, id: &str) -> Option<Member> {
        let mut known = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let key = (team.to_owned(), id.to_owned());
        match known.get(&key) {
            Some((until, member)) if Instant::now() < *until => Some(member.clone()),
            Some(_) => {
                known.remove(&key);
                None
            }
            None => None,
        }
    }

    /// Record the outcome of a lookup that just asked Slack.
    pub(crate) fn observe(&self, team: &str, id: &str, outcome: &anyhow::Result<Member>) {
        let mut known = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let key = (team.to_owned(), id.to_owned());
        let member = match outcome {
            Ok(member) if member.eligible && member.id == id && member.team_id == team => member,
            _ => {
                known.remove(&key);
                return;
            }
        };
        let now = Instant::now();
        if known.len() >= CAPACITY && !known.contains_key(&key) {
            known.retain(|_, (until, _)| now < *until);
        }
        if known.len() >= CAPACITY && !known.contains_key(&key) {
            // Still full of live entries: drop the one closest to expiry.
            let oldest = known
                .iter()
                .min_by_key(|(_, (until, _))| *until)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                known.remove(&oldest);
            }
        }
        known.insert(key, (now + TTL, member.clone()));
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(id: &str, eligible: bool) -> anyhow::Result<Member> {
        Ok(Member {
            id: id.into(),
            name: id.into(),
            team_id: "T1".into(),
            eligible,
            admin: false,
        })
    }

    #[tokio::test(start_paused = true)]
    async fn eligible_members_are_kept_for_thirty_seconds_per_workspace() {
        let members = Members::default();
        assert!(members.recent("T1", "U1").is_none());
        members.observe("T1", "U1", &member("U1", true));
        assert_eq!(members.recent("T1", "U1").unwrap().id, "U1");
        // Another member or workspace never reads this entry.
        assert!(members.recent("T1", "U2").is_none());
        assert!(members.recent("T2", "U1").is_none());
        tokio::time::advance(TTL - Duration::from_millis(1)).await;
        assert!(members.recent("T1", "U1").is_some());
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(members.recent("T1", "U1").is_none());
        assert_eq!(members.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn failures_and_ineligible_answers_are_not_kept_and_evict() {
        let members = Members::default();
        members.observe("T1", "U1", &member("U1", false));
        members.observe("T1", "U2", &Err(anyhow::anyhow!("offline")));
        // An answer for someone else or another workspace is not kept either.
        members.observe("T1", "U3", &member("U4", true));
        members.observe("T2", "U5", &member("U5", true));
        assert_eq!(members.len(), 0);

        for outcome in [member("U1", false), Err(anyhow::anyhow!("offline"))] {
            members.observe("T1", "U1", &member("U1", true));
            assert!(members.recent("T1", "U1").is_some());
            members.observe("T1", "U1", &outcome);
            assert!(members.recent("T1", "U1").is_none());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_cache_stays_bounded() {
        let members = Members::default();
        for n in 0..CAPACITY {
            let id = format!("U{n}");
            members.observe("T1", &id, &member(&id, true));
            tokio::time::advance(Duration::from_millis(1)).await;
        }
        assert_eq!(members.len(), CAPACITY);
        // Full of live entries: the one closest to expiry makes room.
        members.observe("T1", "UNEW", &member("UNEW", true));
        assert_eq!(members.len(), CAPACITY);
        assert!(members.recent("T1", "U0").is_none());
        assert!(members.recent("T1", "U1").is_some());
        assert!(members.recent("T1", "UNEW").is_some());
        // Refreshing a known member evicts nobody.
        members.observe("T1", "U1", &member("U1", true));
        assert!(members.recent("T1", "U2").is_some());
        // Expired entries are cleared before anything live is dropped.
        tokio::time::advance(TTL).await;
        members.observe("T1", "ULATER", &member("ULATER", true));
        assert_eq!(members.len(), 1);
    }
}
