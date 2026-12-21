//! Shared host contract for plugin steps: a step the plugin ran but the host
//! refused is reported as a plugin contract failure.
use anyhow::Result;

/// A step the plugin ran but the host refused is a plugin contract failure.
pub(crate) fn contract<T>(
    plugin: &crate::plugins::Bundle,
    start: std::time::Instant,
    checked: Result<T>,
) -> Result<T> {
    checked.map_err(|e| {
        let class = crate::diag::Class::PluginContract;
        crate::plugins::rejected(plugin, class, start);
        e.context(crate::diag::Fault::new(class, "plugin step rejected"))
    })
}
