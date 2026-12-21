//! Whose credential a brokered request uses.
//!
//! Only the host builds a [`Principal`], from the verified Slack channel and
//! that channel's approved grant for the plugin. Neither the model nor the
//! plugin can name a connection: tool arguments and plugin plans carry no
//! principal, and [`super::Broker::execute`] takes one only from here.
//! PAS-3956 calls [`Principal::resolve`] with the channel and grants of the
//! admitted job.

use super::manifest::Access;
use crate::Grant;
use anyhow::{Context, Result, bail, ensure};

/// How a request is attributed. Only channel connections exist today.
/// Personal tokens (PAS-3960) will use their own store namespace and are
/// refused until then.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mode {
    Channel,
    #[cfg_attr(
        not(test),
        allow(
            dead_code,
            reason = "refused until personal tokens exist; a test pins the refusal"
        )
    )]
    Personal,
}

/// A host-resolved credential principal for one plugin and access class.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Principal {
    plugin: String,
    connection: String,
    access: Access,
    channel: String,
}

impl Principal {
    /// The principal the approved grant of `channel` names for `plugin` and
    /// `access`. `grants` must be the verified channel's grants, such as the
    /// approved snapshot admitted with a job. Unapproved grants, other
    /// plugins, the other access class and unsupported modes fail closed.
    pub(crate) fn resolve(
        mode: Mode,
        channel: &str,
        grants: &[Grant],
        plugin: &str,
        access: Access,
    ) -> Result<Self> {
        if mode != Mode::Channel {
            bail!("unsupported credential mode");
        }
        ensure!(slack_channel(channel), "unverified channel");
        let grant = grants
            .iter()
            .find(|g| g.approved && g.plugin == plugin && granted(g.operation) == access)
            .context("channel has no approved grant for this plugin")?;
        ensure!(
            super::connection_id(&grant.connection),
            "invalid connection"
        );
        Ok(Self {
            plugin: plugin.to_owned(),
            connection: grant.connection.clone(),
            access,
            channel: channel.to_owned(),
        })
    }

    pub(crate) fn plugin(&self) -> &str {
        &self.plugin
    }
    pub(crate) fn connection(&self) -> &str {
        &self.connection
    }
    pub(crate) fn access(&self) -> Access {
        self.access
    }
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "only broker tests read the resolved channel")
    )]
    pub(crate) fn channel(&self) -> &str {
        &self.channel
    }

    /// The shared connection, for broker tests that exercise transport only.
    #[cfg(test)]
    pub(crate) fn shared(plugin: &str, access: Access) -> Self {
        Self {
            plugin: plugin.to_owned(),
            connection: super::SHARED.to_owned(),
            access,
            channel: "C1".to_owned(),
        }
    }
}

fn slack_channel(id: &str) -> bool {
    (2..=32).contains(&id.len())
        && matches!(id.as_bytes()[0], b'C' | b'G')
        && id
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn granted(access: crate::Access) -> Access {
    match access {
        crate::Access::Read => Access::Read,
        crate::Access::Write => Access::Write,
    }
}
