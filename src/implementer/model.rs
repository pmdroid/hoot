//! The Implementer's model, chosen under Settings → Intelligence.
//!
//! Without a choice the Implementer uses the chat model. An admin can pick
//! another OpenRouter model, but only one that the catalog offers for chat
//! with tool calls. [`pin`] fixes the model, the setting revision it was
//! chosen under, its limits and its prices when a job is admitted, so a later
//! change to the setting only affects later jobs. [`recheck`] runs before each
//! dispatch: when the pinned model leaves the catalog, loses tool calls, or
//! its route gets more expensive or smaller, the job stops being dispatched.
//! The OpenRouter key stays on the host and is never part of a pin.
use crate::{App, Model, ModelBudget, providers::openrouter};
use serde::{Deserialize, Serialize};

/// Why a model could not be pinned or dispatched. Fixed words, safe to log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// No chat model is set up, so there is nothing to inherit.
    NoChatModel,
    InvalidModel,
    /// The catalog does not offer the model for chat.
    Unavailable,
    /// The model does not take tool calls.
    NoTools,
    /// The catalog or the model's limits could not be read.
    CatalogUnavailable,
    /// The route's prices rose, or became unknown, since admission.
    PriceChanged,
    /// The route's context or output limit shrank since admission.
    LimitsChanged,
}

impl Refusal {
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::NoChatModel => "no_chat_model",
            Self::InvalidModel => "invalid_model",
            Self::Unavailable => "model_unavailable",
            Self::NoTools => "model_without_tool_calls",
            Self::CatalogUnavailable => "model_catalog_unavailable",
            Self::PriceChanged => "model_price_changed",
            Self::LimitsChanged => "model_limits_changed",
        }
    }
}

/// What a job keeps of its model from admission on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pinned {
    pub(crate) model: String,
    /// The workspace settings revision the model was chosen under.
    pub(crate) revision: i64,
    /// True when the model came from the chat model, not a choice.
    pub(crate) inherited: bool,
    pub(crate) context: Option<usize>,
    pub(crate) output: Option<u64>,
    /// Prompt and output ceilings in nano-USD per token.
    pub(crate) price_nanos: Option<[u64; 2]>,
    #[serde(default)]
    pub(crate) vision: bool,
    /// Admission fixes the source alongside the model. Steering changes neither.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) repository: Option<crate::results::Source>,
}

/// The workspace's choice. `None` inherits the chat model.
pub(crate) async fn choice(app: &App) -> anyhow::Result<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT implementer_model FROM workspace WHERE team_id=$1 AND generation=$2",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_one(&app.db)
    .await?)
}

/// The model future jobs would use, if it is a valid ID.
pub(crate) fn selected<'a>(choice: Option<&'a str>, chat: &'a str) -> Option<&'a str> {
    if chat.is_empty() {
        return None;
    }
    Some(choice.unwrap_or(chat)).filter(|id| openrouter::valid_model(id))
}

/// Whether the catalog offers `id` for chat with tool calls.
pub(crate) fn offered(models: &[Model], id: &str) -> Result<(), Refusal> {
    let model = models
        .iter()
        .find(|model| model.id == id && model.chat)
        .ok_or(Refusal::Unavailable)?;
    if model.tools {
        Ok(())
    } else {
        Err(Refusal::NoTools)
    }
}

/// Pins the model for a job being admitted, from the catalog and the
/// model's live limits and prices.
pub(crate) fn decide(
    choice: Option<&str>,
    chat: &str,
    revision: i64,
    models: &[Model],
    budget: &ModelBudget,
) -> Result<Pinned, Refusal> {
    if chat.is_empty() {
        return Err(Refusal::NoChatModel);
    }
    let model = selected(choice, chat).ok_or(Refusal::InvalidModel)?;
    offered(models, model)?;
    Ok(Pinned {
        model: model.to_owned(),
        revision,
        inherited: choice.is_none(),
        context: budget.context,
        output: budget.output,
        price_nanos: budget.price_nanos,
        repository: None,
        vision: budget.vision && budget.price_nanos.is_some(),
    })
}

/// Whether a pinned model may still be dispatched, given the live catalog
/// and the model's live limits and prices. The setting itself is not read:
/// a new choice only applies to jobs admitted after it.
pub(crate) fn still_allowed(
    pinned: &Pinned,
    models: &[Model],
    budget: &ModelBudget,
) -> Result<(), Refusal> {
    if !openrouter::valid_model(&pinned.model) {
        return Err(Refusal::InvalidModel);
    }
    offered(models, &pinned.model)?;
    match (pinned.price_nanos, budget.price_nanos) {
        (None, _) => {}
        (Some(_), None) => return Err(Refusal::PriceChanged),
        (Some([prompt, output]), Some([live_prompt, live_output])) => {
            if live_prompt > prompt || live_output > output {
                return Err(Refusal::PriceChanged);
            }
        }
    }
    let shrank = |pinned: Option<u64>, live: Option<u64>| matches!((pinned, live), (Some(pinned), Some(live)) if live < pinned);
    if shrank(
        pinned.context.map(|n| n as u64),
        budget.context.map(|n| n as u64),
    ) || shrank(pinned.output, budget.output)
    {
        return Err(Refusal::LimitsChanged);
    }
    Ok(())
}

/// [`decide`] with the workspace's choice, catalog and the model's live
/// budget. `chat` is the workspace's chat model and `revision` its settings
/// revision.
pub(crate) async fn pin(
    app: &App,
    key: &str,
    chat: &str,
    revision: i64,
) -> Result<Pinned, Refusal> {
    let choice = choice(app).await.map_err(|_| Refusal::CatalogUnavailable)?;
    let model = selected(choice.as_deref(), chat).ok_or(if chat.is_empty() {
        Refusal::NoChatModel
    } else {
        Refusal::InvalidModel
    })?;
    let models = app
        .providers
        .models(key)
        .await
        .map_err(|_| Refusal::CatalogUnavailable)?;
    let budget = app
        .providers
        .model_budget(key, model)
        .await
        .map_err(|_| Refusal::CatalogUnavailable)?;
    decide(choice.as_deref(), chat, revision, &models, &budget)
}

/// [`still_allowed`] against the live catalog and budget.
pub(crate) async fn recheck(app: &App, key: &str, pinned: &Pinned) -> Result<(), Refusal> {
    let models = app
        .providers
        .models(key)
        .await
        .map_err(|_| Refusal::CatalogUnavailable)?;
    let budget = app
        .providers
        .model_budget(key, &pinned.model)
        .await
        .map_err(|_| Refusal::CatalogUnavailable)?;
    still_allowed(pinned, &models, &budget)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str, tools: bool, chat: bool) -> Model {
        Model {
            context_length: None,
            max_completion: None,
            id: id.into(),
            name: id.into(),
            tools,
            chat,
        }
    }

    fn catalog() -> Vec<Model> {
        vec![
            model("chat/model", true, true),
            model("coder/model", true, true),
            model("text/only", false, true),
            model("embed/model", true, false),
        ]
    }

    fn budget(prices: Option<[u64; 2]>, context: usize, output: u64) -> ModelBudget {
        ModelBudget {
            context: Some(context),
            output: Some(output),
            price_nanos: prices,
            tool_choice: true,
            vision: false,
        }
    }

    #[test]
    fn the_chat_model_is_inherited_unless_an_admin_picks_another() {
        let live = budget(Some([100, 400]), 200_000, 32_000);
        let inherited = decide(None, "chat/model", 4, &catalog(), &live).unwrap();
        assert_eq!(inherited.model, "chat/model");
        assert!(inherited.inherited);
        assert_eq!(inherited.revision, 4);
        assert_eq!(inherited.price_nanos, Some([100, 400]));
        assert_eq!(inherited.context, Some(200_000));

        let picked = decide(Some("coder/model"), "chat/model", 5, &catalog(), &live).unwrap();
        assert_eq!(picked.model, "coder/model");
        assert!(!picked.inherited);
        assert_eq!(
            selected(Some("coder/model"), "chat/model"),
            Some("coder/model")
        );
        assert_eq!(selected(None, ""), None);
    }

    #[test]
    fn unavailable_disallowed_or_text_only_models_are_refused() {
        let live = budget(Some([1, 1]), 1, 1);
        for (choice, chat, reason) in [
            (None, "", Refusal::NoChatModel),
            (Some("coder/model"), "", Refusal::NoChatModel),
            (Some("has space"), "chat/model", Refusal::InvalidModel),
            (Some(""), "chat/model", Refusal::InvalidModel),
            (Some("gone/model"), "chat/model", Refusal::Unavailable),
            (Some("embed/model"), "chat/model", Refusal::Unavailable),
            (Some("text/only"), "chat/model", Refusal::NoTools),
            (None, "text/only", Refusal::NoTools),
        ] {
            assert_eq!(
                decide(choice, chat, 1, &catalog(), &live).unwrap_err(),
                reason,
                "{choice:?} {chat}"
            );
        }
    }

    #[test]
    fn a_pinned_job_stops_when_its_model_is_revoked_or_its_route_changes() {
        let live = budget(Some([100, 400]), 200_000, 32_000);
        let pinned = decide(Some("coder/model"), "chat/model", 5, &catalog(), &live).unwrap();
        assert!(still_allowed(&pinned, &catalog(), &live).is_ok());
        // Cheaper or larger is fine.
        assert!(
            still_allowed(
                &pinned,
                &catalog(),
                &budget(Some([50, 400]), 400_000, 64_000)
            )
            .is_ok()
        );

        let without: Vec<_> = catalog()
            .into_iter()
            .filter(|model| model.id != "coder/model")
            .collect();
        assert_eq!(
            still_allowed(&pinned, &without, &live),
            Err(Refusal::Unavailable)
        );
        let mut text_only = catalog();
        text_only[1].tools = false;
        assert_eq!(
            still_allowed(&pinned, &text_only, &live),
            Err(Refusal::NoTools)
        );
        for changed in [
            budget(Some([101, 400]), 200_000, 32_000),
            budget(Some([100, 401]), 200_000, 32_000),
            budget(None, 200_000, 32_000),
        ] {
            assert_eq!(
                still_allowed(&pinned, &catalog(), &changed),
                Err(Refusal::PriceChanged)
            );
        }
        for smaller in [
            budget(Some([100, 400]), 100_000, 32_000),
            budget(Some([100, 400]), 200_000, 16_000),
        ] {
            assert_eq!(
                still_allowed(&pinned, &catalog(), &smaller),
                Err(Refusal::LimitsChanged)
            );
        }
    }

    #[test]
    fn a_new_setting_does_not_move_a_pinned_job() {
        let live = budget(Some([100, 400]), 200_000, 32_000);
        let pinned = decide(None, "chat/model", 4, &catalog(), &live).unwrap();
        // The admin now picks another model: future jobs get it, and the
        // pinned job still runs on its own model.
        let next = decide(Some("coder/model"), "chat/model", 5, &catalog(), &live).unwrap();
        assert_eq!(next.model, "coder/model");
        assert_eq!(pinned.model, "chat/model");
        assert!(still_allowed(&pinned, &catalog(), &live).is_ok());
        let json = serde_json::to_string(&pinned).unwrap();
        assert!(!json.contains("key"));
        assert_eq!(serde_json::from_str::<Pinned>(&json).unwrap(), pinned);
    }
}
