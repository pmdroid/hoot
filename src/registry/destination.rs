//! Materialize the single reviewed origin of a portable HTTP archive.
//! Active manifests and the broker always see concrete, approved origins.
use super::*;
use broker::manifest::{self, DESTINATION_ORIGIN};

const ACCESS: &str = "/manifest.json/access/plugins/0";

pub(super) fn field(data: &Value) -> Option<&Value> {
    data.pointer(ACCESS)?.get("destination")
}

pub(super) fn origin(data: &Value) -> Option<&Value> {
    data.pointer(ACCESS)?.get("origins")
}

fn reserved_placeholder(raw: &str) -> bool {
    url::Url::parse(raw)
        .ok()
        .and_then(|url| {
            url.host_str().map(|host| {
                let host = host.trim_end_matches('.');
                host == "invalid" || host.ends_with(".invalid")
            })
        })
        .unwrap_or(false)
}

pub(super) fn unresolved(data: &Value) -> bool {
    field(data).is_some()
        || origin(data)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(reserved_placeholder)
}

pub(super) fn bind(payload: &[u8], input: &str) -> Result<Vec<u8>> {
    // Validate both the original package and the resulting fixed-origin archive.
    archive::decode(payload)?;
    let mut data: Value = serde_json::from_slice(payload)?;
    ensure!(
        field(&data).is_some(),
        "archive does not declare a destination"
    );
    let raw = input.trim().strip_suffix('/').unwrap_or(input.trim());
    ensure!(
        raw.len() <= 180 && !reserved_placeholder(raw),
        "invalid destination"
    );
    manifest::origin(raw)?;
    ensure!(
        crate::egress::admit(&url::Url::parse(raw)?).is_ok(),
        "destination must be a public HTTPS service, not a local or private address"
    );

    let access = data.pointer_mut(ACCESS).context("missing access")?;
    ensure!(
        access["origins"] == json!([DESTINATION_ORIGIN]),
        "invalid destination declaration"
    );
    for operation in access["operations"]
        .as_object_mut()
        .context("operations")?
        .values_mut()
    {
        ensure!(
            operation["origin"] == DESTINATION_ORIGIN,
            "operation destination mismatch"
        );
        operation["origin"] = json!(raw);
    }
    access["origins"] = json!([raw]);
    access.as_object_mut().unwrap().remove("destination");
    let bound = serde_json::to_vec(&data)?;
    archive::decode(&bound)?;
    Ok(bound)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        let mut data: Value = serde_json::from_slice(include_bytes!("queue.hoot")).unwrap();
        let access = data.pointer_mut(ACCESS).unwrap();
        access["destination"] = json!({"label": "Queue service URL"});
        access["origins"] = json!([DESTINATION_ORIGIN]);
        for op in access["operations"].as_object_mut().unwrap().values_mut() {
            op["origin"] = json!(DESTINATION_ORIGIN);
        }
        data
    }

    #[test]
    fn generic_destination_binds_a_second_plugin_without_editing_routes_or_code() -> Result<()> {
        let data = sample();
        assert!(unresolved(&data));
        let raw = serde_json::to_vec(&data)?;
        let target = "https://tenant.queue.example:8443";
        let bound = bind(&raw, &format!("{target}/"))?;
        let new: Value = serde_json::from_slice(&bound)?;
        let mut expected = data.clone();
        expected
            .pointer_mut(ACCESS)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("destination");
        expected.pointer_mut(ACCESS).unwrap()["origins"] = json!([target]);
        for op in expected.pointer_mut(ACCESS).unwrap()["operations"]
            .as_object_mut()
            .unwrap()
            .values_mut()
        {
            op["origin"] = json!(target);
        }
        assert_eq!(new, expected);
        assert!(!unresolved(&new));
        assert!(bind(&bound, "https://different.example").is_err());
        for invalid in [
            "http://tenant.queue.example",
            "https://tenant.queue.example/extra",
            "https://tenant.queue.example?x=1",
            "https://tenant.queue.example#anchor",
            "https://tenant.queue.example@different.example",
            DESTINATION_ORIGIN,
        ] {
            assert!(bind(&raw, invalid).is_err(), "{invalid}");
        }
        Ok(())
    }

    #[test]
    fn destination_must_be_a_public_service_at_save_time() -> Result<()> {
        let raw = serde_json::to_vec(&sample())?;
        for local in [
            "https://127.0.0.1",
            "https://10.0.0.8:8443",
            "https://169.254.169.254",
            "https://192.168.1.20",
            "https://[::1]",
            "https://[::ffff:a00:8]",
            "https://[fd00::8]:8443",
            "https://localhost",
            "https://queue",
            "https://queue.local",
            "https://queue.internal:8443",
            "https://queue.default.svc.cluster.local",
        ] {
            let error = bind(&raw, local).unwrap_err().to_string();
            assert_eq!(
                error, "destination must be a public HTTPS service, not a local or private address",
                "{local}"
            );
        }
        for public in ["https://tenant.queue.example", "https://1.1.1.1:8443"] {
            assert!(bind(&raw, public).is_ok(), "{public}");
        }
        Ok(())
    }

    #[test]
    fn generic_destination_refuses_a_second_origin() -> Result<()> {
        let mut data = sample();
        let access = data.pointer_mut(ACCESS).unwrap();
        access["origins"] = json!([DESTINATION_ORIGIN, "https://other.example"]);
        access["operations"]["items"]["origin"] = json!("https://other.example");
        assert!(bind(&serde_json::to_vec(&data)?, "https://tenant.queue.example").is_err());
        Ok(())
    }
}
