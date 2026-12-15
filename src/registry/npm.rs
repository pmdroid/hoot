use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::Sha512;
use std::io::Read;

fn part(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c))
}

async fn get(app: &App, url: &str, limit: usize) -> Result<Vec<u8>> {
    #[cfg(test)]
    let url = app
        .setup
        .endpoint
        .as_ref()
        .map(|base| url.replace("https://registry.npmjs.org", base))
        .unwrap_or_else(|| url.to_owned());
    let mut response = app.http.get(url).send().await?;
    ensure!(response.status() == 200, "registry response");
    let mut buf = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(buf.len() + chunk.len() <= limit, "package too large");
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

pub(super) async fn fetch(app: &App, name: &str, version: &str) -> Result<(Vec<u8>, Value)> {
    let (scope, package) = name
        .strip_prefix('@')
        .and_then(|n| n.split_once('/'))
        .context("scoped package")?;
    ensure!(
        name.len() <= 120 && part(scope) && part(package),
        "package name"
    );
    let tag = if version.is_empty() {
        "latest"
    } else {
        version
    };
    ensure!(version.is_empty() || exact(version), "exact version");
    let url = format!("https://registry.npmjs.org/@{scope}%2F{package}/{tag}");
    let metadata: Value = serde_json::from_slice(&get(app, &url, 512 * 1024).await?)?;
    let resolved = metadata["version"].as_str().context("version")?;
    ensure!(
        metadata["name"] == name && exact(resolved) && (version.is_empty() || version == resolved),
        "registry mismatch"
    );
    let tarball = format!("https://registry.npmjs.org/{name}/-/{package}-{resolved}.tgz");
    ensure!(metadata["dist"]["tarball"] == tarball, "unexpected tarball");
    let data = get(app, &tarball, archive::LIMIT * 2).await?;
    let integrity = metadata["dist"]["integrity"]
        .as_str()
        .context("integrity")?;
    let payload = unpack(&data, integrity, name, resolved)?;
    let account = metadata["_npmUser"]["name"]
        .as_str()
        .filter(|s| s.len() <= 128 && part(s));
    Ok((payload, json!({"account":account,"integrity":integrity})))
}

fn exact(s: &str) -> bool {
    s.len() <= 40
        && s.split('.').count() == 3
        && s.split('.')
            .all(|n| n.parse::<u32>().is_ok_and(|v| v.to_string() == n))
}

fn unpack(data: &[u8], integrity: &str, name: &str, version: &str) -> Result<Vec<u8>> {
    ensure!(
        integrity == format!("sha512-{}", STANDARD.encode(Sha512::digest(data))),
        "integrity mismatch"
    );
    let mut decoded = Vec::new();
    flate2::read::GzDecoder::new(data)
        .take((archive::LIMIT * 4 + 1) as u64)
        .read_to_end(&mut decoded)?;
    ensure!(decoded.len() <= archive::LIMIT * 4, "decompressed limit");
    let mut tar = tar::Archive::new(decoded.as_slice());
    let mut bundle = None;
    let mut meta = None;
    for (i, file) in tar.entries()?.raw(true).enumerate() {
        let mut file = file?;
        ensure!(
            i < 128 && file.header().entry_type().is_file(),
            "unexpected tar entry"
        );
        let target = match file.path_bytes().as_ref() {
            b"package/plugin.hoot" => &mut bundle,
            b"package/package.json" => &mut meta,
            _ => continue,
        };
        ensure!(
            target.is_none() && file.size() <= archive::LIMIT as u64,
            "invalid file"
        );
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        *target = Some(bytes);
    }
    let package: Value = serde_json::from_slice(&meta.context("missing package")?)?;
    let bytes = bundle.context("missing bundle")?;
    let value: Value = serde_json::from_slice(&bytes)?;
    ensure!(
        package["name"] == name
            && package["version"] == version
            && value["manifest.json"]["version"] == version,
        "package mismatch"
    );
    Ok(bytes)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;
    pub(crate) fn package(name: &str, version: &str, bytes: &[u8]) -> Result<(Vec<u8>, String)> {
        let package=json!({"name":name,"version":version,"scripts":{"install":"exit 1"},"dependencies":{"ignored":"1.0.0"}}).to_string();
        let mut tar = tar::Builder::new(Vec::new());
        for (path, body) in [
            ("package/package.json", package.as_bytes()),
            ("package/plugin.hoot", bytes),
        ] {
            let mut h = tar::Header::new_gnu();
            h.set_size(body.len() as u64);
            h.set_cksum();
            tar.append_data(&mut h, path, body)?;
        }
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), Default::default());
        gz.write_all(&tar.into_inner()?)?;
        let data = gz.finish()?;
        let sri = format!("sha512-{}", STANDARD.encode(Sha512::digest(&data)));
        Ok((data, sri))
    }
    #[test]
    fn prebuilt_only() -> Result<()> {
        let name = "@fixture/queue";
        let bytes = include_bytes!("queue.hoot");
        let archive: Value = serde_json::from_slice(bytes)?;
        let version = archive["manifest.json"]["version"].as_str().unwrap();
        let (data, sri) = package(name, version, bytes)?;
        assert_eq!(unpack(&data, &sri, name, version)?, bytes);
        assert!(unpack(&data, "sha512-invalid", name, version).is_err());
        assert!(unpack(&data, &sri, name, "2.99.0").is_err());
        assert!(!part("../evil") && !exact("^1.0.0"));
        Ok(())
    }
}
