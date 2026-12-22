//! OpenRouter's image endpoint: one picture from one prompt.
//!
//! Hoot fixes everything but the prompt. The address is constant, the model is
//! the one an admin picked, the request asks for one square PNG and names no
//! reference image. Each request is pinned to one provider route whose listed
//! price was worked out first, and it is never retried, because every request
//! is paid.
//!
//! The image endpoint's `provider` object takes no `data_collection` field, so
//! the account's own privacy settings at OpenRouter decide the data policy.
use anyhow::{Result, ensure};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use serde_json::{Value, json};
use std::time::Duration;

use super::super::Client;
use crate::{
    ImageMade, ImageModel, ImageRequest, ImageRoute,
    diag::{Class, Fault},
};

const MODELS: &str = "https://openrouter.ai/api/v1/images/models";
const IMAGES: &str = "https://openrouter.ai/api/v1/images";
pub(crate) const OPERATION: &str = "openrouter.image";
/// A 5 MB PNG as base64, with room for the JSON around it.
const RESPONSE_BYTES: usize = 7_200_000;
const CATALOG_BYTES: usize = 4 * 1024 * 1024;
/// Megapixels of the fixed 1K square picture, 1024 by 1024.
const MEGAPIXELS: f64 = 1.048_576;

tokio::task_local! {
    static ATTEMPT_TIMEOUT: Duration;
}

/// The time one image request may take. Set by [`Client::image_request`].
pub(in crate::providers) fn attempt_timeout() -> Duration {
    ATTEMPT_TIMEOUT
        .try_with(|timeout| *timeout)
        .unwrap_or(Duration::from_secs(60))
}

/// `author/name`, from characters that are safe inside a URL path.
pub(crate) fn valid_model(id: &str) -> bool {
    let part = |part: &str| {
        (1..=128).contains(&part.len())
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-:".contains(&b))
            && !part.starts_with('.')
    };
    matches!(id.split_once('/'), Some((author, name)) if part(author) && part(name))
}

fn offers(params: &Value, name: &str, value: &str) -> bool {
    params[name]["type"] == "enum"
        && params[name]["values"]
            .as_array()
            .is_some_and(|values| values.iter().any(|v| v == value))
}

/// The fixed request fits these parameters: one square PNG from text alone.
fn fits(params: &Value) -> bool {
    let one = &params["n"];
    let references = &params["input_references"];
    offers(params, "output_format", "png")
        && offers(params, "aspect_ratio", "1:1")
        && one["type"] == "range"
        && one["min"].as_f64().is_some_and(|min| min <= 1.0)
        && one["max"].as_f64().is_some_and(|max| max >= 1.0)
        && (references.is_null() || references["min"].as_f64().is_some_and(|min| min <= 0.0))
}

fn catalog(body: &Value) -> Result<Vec<ImageModel>> {
    let rows = body["data"]
        .as_array()
        .ok_or_else(|| Fault::new(Class::InvalidResponse, "image catalog missing"))?;
    Ok(rows
        .iter()
        .filter_map(|row| {
            let id = row["id"].as_str().filter(|id| valid_model(id))?;
            let image = row["architecture"]["output_modalities"]
                .as_array()
                .is_some_and(|kinds| kinds.iter().any(|kind| kind == "image"));
            (image && fits(&row["supported_parameters"])).then(|| ImageModel {
                id: id.to_owned(),
                name: row["name"]
                    .as_str()
                    .unwrap_or(id)
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(200)
                    .collect(),
            })
        })
        .collect())
}

/// Dollars to micro-USD, rounded up. `None` for anything that is not a plain
/// small amount.
fn micros(usd: f64) -> Option<u64> {
    (usd.is_finite() && (0.0..1000.0).contains(&usd))
        // Remove binary noise before rounding up, so 0.05 is 50,000.
        .then(|| ((usd * 1e9).round() / 1e3).ceil() as u64)
}

/// The listed price of one request on one route, or `None` when it cannot
/// be worked out before the request. Entries that differ only by variant are
/// alternatives, so the dearest one counts.
fn listed(pricing: &Value, resolution: bool, prompt_bytes: usize) -> Option<u64> {
    let (mut picture, mut text): (Option<f64>, f64) = (None, 0.0);
    for entry in pricing.as_array()? {
        let cost = entry["cost_usd"].as_f64().filter(|c| *c >= 0.0)?;
        let unit = entry["unit"].as_str()?;
        match entry["billable"].as_str()? {
            "output_image" => {
                let one = match unit {
                    "image" | "request" => cost,
                    // The picture's size is known only where the route takes
                    // the fixed resolution tier.
                    "megapixel" if resolution => cost * MEGAPIXELS,
                    _ => return None,
                };
                picture = Some(picture.map_or(one, |seen| seen.max(one)));
            }
            "input_text" => {
                let one = match unit {
                    // A token is at least one byte of the prompt.
                    "token" => cost * prompt_bytes as f64,
                    "request" => cost,
                    _ => return None,
                };
                text = text.max(one);
            }
            // Hoot sends no image, font or reference, so these never bill.
            "input_image" | "input_reference" | "input_font" => {}
            _ => return None,
        }
    }
    micros(picture? + text)
}

/// The cheapest route that fits the fixed request and has a listed price.
fn route(body: &Value, prompt_bytes: usize) -> Option<ImageRoute> {
    body["endpoints"]
        .as_array()?
        .iter()
        .filter_map(|endpoint| {
            let provider = endpoint["provider_slug"].as_str().filter(|slug| {
                (1..=64).contains(&slug.len())
                    && slug
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
            })?;
            let params = &endpoint["supported_parameters"];
            if !fits(params) {
                return None;
            }
            let resolution = offers(params, "resolution", "1K");
            Some(ImageRoute {
                provider: provider.to_owned(),
                micro_usd: listed(&endpoint["pricing"], resolution, prompt_bytes)?,
                resolution,
            })
        })
        .min_by_key(|route| route.micro_usd)
}

fn body(request: &ImageRequest<'_>) -> Value {
    let mut body = json!({
        "model": request.model,
        "prompt": request.prompt,
        "n": 1,
        "output_format": "png",
        "aspect_ratio": "1:1",
        // The route the listed price was read from, and no other.
        "provider": {"only": [request.route.provider], "allow_fallbacks": false},
    });
    if request.route.resolution {
        body["resolution"] = json!("1K");
    }
    body
}

/// Exactly one PNG under the size limit, and the cost the provider reported.
fn made(body: &Value) -> Result<ImageMade> {
    let invalid = || Fault::new(Class::InvalidResponse, "image response invalid");
    let [picture] = body["data"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(invalid)?
    else {
        return Err(invalid().into());
    };
    ensure!(
        picture["media_type"].is_null() || picture["media_type"] == "image/png",
        invalid()
    );
    let text = picture["b64_json"].as_str().ok_or_else(invalid)?;
    let text = text.strip_prefix("data:image/png;base64,").unwrap_or(text);
    // Refuse an oversized picture before decoding it.
    ensure!(
        text.len() / 4 * 3 < crate::artifacts::MAX_PNG + 3,
        Fault::new(Class::TooLarge, "image too large")
    );
    let png = STANDARD
        .decode(text)
        .or_else(|_| STANDARD_NO_PAD.decode(text))
        .map_err(|_| invalid())?;
    ensure!(crate::artifacts::png(&png), invalid());
    Ok(ImageMade {
        png,
        cost_micro_usd: body["usage"]["cost"].as_f64().and_then(micros),
    })
}

impl Client {
    pub(in crate::providers) async fn image_catalog(&self, key: &str) -> Result<Vec<ImageModel>> {
        catalog(
            &self
                .request(
                    "openrouter.image_catalog",
                    self.http.get(MODELS),
                    key,
                    CATALOG_BYTES,
                )
                .await?,
        )
    }

    pub(in crate::providers) async fn image_endpoints(
        &self,
        key: &str,
        model: &str,
        prompt_bytes: usize,
    ) -> Result<ImageRoute> {
        ensure!(
            valid_model(model),
            Fault::new(Class::Rejected, "invalid image model")
        );
        let listing = self
            .request(
                "openrouter.image_endpoints",
                self.http.get(format!("{MODELS}/{model}/endpoints")),
                key,
                CATALOG_BYTES,
            )
            .await?;
        ensure!(
            listing["id"] == model,
            Fault::new(Class::InvalidResponse, "image endpoints mismatch")
        );
        route(&listing, prompt_bytes).ok_or_else(|| {
            Fault::new(Class::Rejected, "no priced PNG route for image model").into()
        })
    }

    pub(in crate::providers) async fn image_request(
        &self,
        key: &str,
        request: &ImageRequest<'_>,
    ) -> Result<ImageMade> {
        ensure!(
            valid_model(request.model),
            Fault::new(Class::Rejected, "invalid image model")
        );
        let send = self.request(
            OPERATION,
            self.http.post(IMAGES).json(&body(request)),
            key,
            RESPONSE_BYTES,
        );
        made(&ATTEMPT_TIMEOUT.scope(request.timeout, send).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(len: usize) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.resize(len.max(8), 0);
        bytes
    }

    fn params() -> Value {
        json!({
            "output_format": {"type":"enum","values":["png","jpeg"]},
            "aspect_ratio": {"type":"enum","values":["1:1","16:9"]},
            "resolution": {"type":"enum","values":["1K","2K"]},
            "n": {"type":"range","min":1,"max":4},
            "input_references": {"type":"range","min":0,"max":10},
        })
    }

    #[test]
    fn the_catalog_lists_only_models_that_fit_the_fixed_request() {
        let row = |id: &str, kinds: Value, params: Value| {
            json!({"id":id,"name":format!("Name\u{7} of {id}"),
                "architecture":{"output_modalities":kinds},"supported_parameters":params})
        };
        let mut jpeg = params();
        jpeg["output_format"]["values"] = json!(["jpeg"]);
        let mut wide = params();
        wide["aspect_ratio"]["values"] = json!(["16:9"]);
        let mut edit = params();
        edit["input_references"]["min"] = json!(1);
        let mut silent = params();
        silent.as_object_mut().unwrap().remove("output_format");
        let mut uncounted = params();
        uncounted.as_object_mut().unwrap().remove("n");
        let mut plain = params();
        plain.as_object_mut().unwrap().remove("input_references");
        plain.as_object_mut().unwrap().remove("resolution");
        let body = json!({"data":[
            row("maker/good", json!(["image"]), params()),
            row("maker/plain", json!(["image","text"]), plain),
            row("maker/jpeg", json!(["image"]), jpeg),
            row("maker/wide", json!(["image"]), wide),
            row("maker/edit", json!(["image"]), edit),
            row("maker/silent", json!(["image"]), silent),
            row("maker/uncounted", json!(["image"]), uncounted),
            row("maker/text", json!(["text"]), params()),
            row("no-slash", json!(["image"]), params()),
            row("maker/../x", json!(["image"]), params()),
            row("maker/a?b", json!(["image"]), params()),
        ]});
        let models = catalog(&body).unwrap();
        assert_eq!(
            models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["maker/good", "maker/plain"]
        );
        assert_eq!(models[0].name, "Name of maker/good");
        assert!(catalog(&json!({"error":"nope"})).is_err());
        assert!(catalog(&json!({"data":[]})).unwrap().is_empty());
    }

    #[test]
    fn model_ids_are_safe_in_a_path() {
        for id in [
            "bytedance-seed/seedream-4.5",
            "openai/gpt-image-2:free",
            "a/b_c",
        ] {
            assert!(valid_model(id), "{id}");
        }
        for id in [
            "", "a", "a/", "/b", "a/b/c", "a/.b", "a/b c", "a/b#c", "a/b%2f", "a\\b/c",
        ] {
            assert!(!valid_model(id), "{id}");
        }
    }

    #[test]
    fn the_listed_price_is_worked_out_before_a_request_or_not_at_all() {
        let price = |entries: Value, resolution| listed(&entries, resolution, 1000);
        let entry = |billable: &str, unit: &str, cost: f64| json!({"billable":billable,"unit":unit,"cost_usd":cost});
        assert_eq!(
            price(json!([entry("output_image", "image", 0.05)]), false),
            Some(50_000)
        );
        assert_eq!(
            price(json!([entry("output_image", "request", 0.007)]), false),
            Some(7_000)
        );
        // Variants are alternatives: the dearest one counts.
        let mut dear = entry("output_image", "image", 0.12);
        dear["variant"] = json!("4K");
        assert_eq!(
            price(json!([entry("output_image", "image", 0.04), dear]), true),
            Some(120_000)
        );
        // A megapixel price needs the fixed resolution tier.
        assert_eq!(
            price(json!([entry("output_image", "megapixel", 0.01)]), true),
            Some(10_486)
        );
        assert_eq!(
            price(json!([entry("output_image", "megapixel", 0.01)]), false),
            None
        );
        // Prompt text is charged at most one token per byte.
        assert_eq!(
            price(
                json!([
                    entry("output_image", "image", 0.02),
                    entry("input_text", "token", 0.000001)
                ]),
                false
            ),
            Some(21_000)
        );
        // What Hoot never sends costs nothing.
        assert_eq!(
            price(
                json!([
                    entry("output_image", "image", 0.02),
                    entry("input_reference", "image", 9.0)
                ]),
                false
            ),
            Some(20_000)
        );
        // A price per output token, an unknown charge or no picture price
        // cannot be checked first.
        for entries in [
            json!([entry("output_image", "token", 0.00004)]),
            json!([
                entry("output_image", "image", 0.02),
                entry("surcharge", "request", 0.1)
            ]),
            json!([entry("input_text", "token", 0.000001)]),
            json!([entry("output_image", "image", -1.0)]),
            json!([entry("output_image", "image", 5000.0)]),
            json!([{"billable":"output_image","unit":"image"}]),
            json!([]),
            json!({}),
        ] {
            assert_eq!(price(entries.clone(), true), None, "{entries}");
        }
        assert_eq!(micros(0.05), Some(50_000));
        assert_eq!(micros(0.000_000_1), Some(1));
        assert_eq!(micros(0.0), Some(0));
        assert_eq!(micros(f64::NAN), None);
    }

    #[test]
    fn the_cheapest_fitting_route_is_pinned() {
        let endpoint = |slug: &str, cost: f64, params: Value| {
            json!({"provider_slug":slug,"supported_parameters":params,
                "pricing":[{"billable":"output_image","unit":"image","cost_usd":cost}]})
        };
        let mut jpeg = params();
        jpeg["output_format"]["values"] = json!(["jpeg"]);
        let mut flat = params();
        flat.as_object_mut().unwrap().remove("resolution");
        let body = json!({"id":"maker/good","endpoints":[
            endpoint("dear", 0.08, params()),
            endpoint("cheap-jpeg", 0.001, jpeg),
            endpoint("fair", 0.03, flat),
            endpoint("bad slug", 0.0001, params()),
            {"provider_slug":"unpriced","supported_parameters":params(),"pricing":[]},
        ]});
        let chosen = route(&body, 1000).unwrap();
        assert_eq!(
            chosen,
            ImageRoute {
                provider: "fair".into(),
                micro_usd: 30_000,
                resolution: false
            }
        );
        let request = ImageRequest {
            model: "maker/good",
            route: &chosen,
            prompt: "A lighthouse at dawn",
            timeout: Duration::from_secs(60),
        };
        assert_eq!(
            body_of(&request),
            json!({"model":"maker/good","prompt":"A lighthouse at dawn","n":1,
                "output_format":"png","aspect_ratio":"1:1",
                "provider":{"only":["fair"],"allow_fallbacks":false}})
        );
        let tiered = ImageRoute {
            provider: "dear".into(),
            micro_usd: 80_000,
            resolution: true,
        };
        assert_eq!(
            body_of(&ImageRequest {
                route: &tiered,
                ..request
            })["resolution"],
            "1K"
        );
        assert_eq!(route(&json!({"endpoints":[]}), 1000), None);
        assert_eq!(route(&json!({}), 1000), None);
    }

    fn body_of(request: &ImageRequest<'_>) -> Value {
        body(request)
    }

    #[test]
    fn only_one_png_under_the_limit_is_kept() {
        let b64 = |bytes: &[u8]| STANDARD.encode(bytes);
        let answer = |data: Value| json!({"created":1,"data":data,"usage":{"cost":0.04}});
        let good = made(&answer(
            json!([{"b64_json":b64(&png(64)),"media_type":"image/png"}]),
        ))
        .unwrap();
        assert_eq!((good.png.len(), good.cost_micro_usd), (64, Some(40_000)));
        // The cost and the media type are optional, and padding may be absent.
        let bare = made(&json!({"data":[{"b64_json":STANDARD_NO_PAD.encode(png(65))}]})).unwrap();
        assert_eq!((bare.png.len(), bare.cost_micro_usd), (65, None));
        let prefixed = format!("data:image/png;base64,{}", b64(&png(40)));
        assert!(made(&answer(json!([{"b64_json":prefixed}]))).is_ok());
        for data in [
            json!([]),
            json!([{"b64_json":b64(&png(64))},{"b64_json":b64(&png(64))}]),
            json!([{"b64_json":b64(b"\xff\xd8\xff jpeg bytes")}]),
            json!([{"b64_json":b64(&png(64)),"media_type":"image/jpeg"}]),
            json!([{"b64_json":"not base64 !"}]),
            json!([{"url":"https://example.org/picture.png"}]),
            json!(null),
        ] {
            assert!(made(&answer(data.clone())).is_err(), "{data}");
        }
        let large = "A".repeat((crate::artifacts::MAX_PNG + 16) / 3 * 4);
        let error = made(&answer(json!([{"b64_json":large}]))).err().unwrap();
        assert_eq!(crate::diag::classify(&error).0, Class::TooLarge);
        assert!(!error.to_string().contains("AAAA"));
    }
}
