//! The standalone Linear issue lookup. `plugins/linear/tools.ts` declares the
//! model-facing `linear_get_issue` tool and binds it to the planner's `issue`
//! operation. The host keeps these argument types and its own key check for
//! the binding, the explicit `@Hoot linear ENG-42` command and validation.
use super::*;

/// The advertised name. Only a declaration bound to `linear/issue` may use it.
pub(super) const NAME: &str = "linear_get_issue";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IssueArgs {
    pub(super) identifier: String,
}
