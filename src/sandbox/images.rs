//! Bounded workspace files for private inspection and final delivery.
//! The untrusted image container is decoded only in the VM. The host accepts
//! a bounded pixel buffer and builds its own PNG without metadata or paths.

use std::time::Duration;

use flate2::{Decompress, FlushDecompress, Status};
use hoot_sandbox_protocol::fs::{EXPORT_COMMAND, ExportRequest, MAX_EXPORT_BYTES, MAX_IMAGE_SIDE};
use hoot_sandbox_protocol::{CommandSpec, OperationId};

use super::files::{FS_TIMEOUT, HelperRun};
use super::ops::{EDIT_HELPER, GUEST_WORKSPACE, Gate, Guest, MIN_BUDGET, Session, timeout_ms};
use super::policy::Action;

impl<G: Guest> Session<G> {
    /// Inspect a PNG or JPEG. Only re-encoded PNG bytes leave this method.
    pub async fn image(
        &self,
        gate: &dyn Gate,
        op: OperationId,
        path: &str,
        budget: Duration,
    ) -> Result<Vec<u8>, &'static str> {
        self.export(gate, op, ExportRequest::Image { path: path.into() }, budget)
            .await
    }

    /// Read a complete UTF-8 text file without numbering, truncation or lossy conversion.
    pub async fn text_file(
        &self,
        gate: &dyn Gate,
        op: OperationId,
        path: &str,
        max_bytes: usize,
        budget: Duration,
    ) -> Result<String, &'static str> {
        let request = ExportRequest::Text {
            path: path.into(),
            max_bytes: max_bytes.try_into().map_err(|_| "invalid file limit")?,
        };
        let bytes = self.export(gate, op, request, budget).await?;
        if bytes.contains(&0) {
            return Err("binary file");
        }
        String::from_utf8(bytes).map_err(|_| "the file is not UTF-8")
    }

    async fn export(
        &self,
        gate: &dyn Gate,
        op: OperationId,
        request: ExportRequest,
        budget: Duration,
    ) -> Result<Vec<u8>, &'static str> {
        let (_, _, output_limit) = request
            .bounds()
            .ok_or("invalid workspace path or file limit")?;
        let limits = self.guest().limits();
        if budget < MIN_BUDGET || output_limit > limits.max_output_limit {
            return Err("insufficient sandbox time or output budget");
        }
        let command = CommandSpec {
            argv: vec![
                EDIT_HELPER.into(),
                EXPORT_COMMAND.into(),
                "--workspace".into(),
                GUEST_WORKSPACE.into(),
                serde_json::to_string(&request).map_err(|_| "invalid file request")?,
            ],
            cwd: None,
            env: vec![],
            timeout_ms: timeout_ms(None, FS_TIMEOUT, budget, &limits),
            output_limit,
        };
        tokio::time::timeout(budget.min(FS_TIMEOUT), async {
            let bytes = match self.run_helper(gate, &op, command).await {
                HelperRun::Done {
                    code: 0, stdout, ..
                } => stdout,
                HelperRun::Done { .. } => {
                    return Err("missing, unsafe, unsupported or oversized file");
                }
                HelperRun::Refused(_) => return Err("workspace read refused"),
                HelperRun::Unknown(_) => return Err("workspace read incomplete"),
            };
            let result = match request {
                ExportRequest::Image { .. } => {
                    tokio::task::spawn_blocking(move || png_from_pixels(&bytes))
                        .await
                        .ok()
                        .flatten()
                        .ok_or("invalid or oversized sandbox image")?
                }
                ExportRequest::Text { .. } => bytes,
            };
            if !gate.allow(Action::Read).await.allowed {
                return Err("workspace access expired");
            }
            Ok(result)
        })
        .await
        .map_err(|_| "workspace read timed out")?
    }
}

fn png_from_pixels(data: &[u8]) -> Option<Vec<u8>> {
    let (header, body) = data.split_at_checked(8)?;
    let width = u32::from_be_bytes(header[..4].try_into().ok()?);
    let height = u32::from_be_bytes(header[4..].try_into().ok()?);
    if !(1..=MAX_IMAGE_SIDE).contains(&width) || !(1..=MAX_IMAGE_SIDE).contains(&height) {
        return None;
    }
    let size = (width * height * 4) as usize;
    let mut pixels = vec![0; size + 1];
    let mut decoder = Decompress::new(true);
    let status = decoder
        .decompress(body, &mut pixels, FlushDecompress::Finish)
        .ok()?;
    if status != Status::StreamEnd
        || decoder.total_in() != body.len() as u64
        || decoder.total_out() != size as u64
    {
        return None;
    }
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&pixels[..size]).ok()?;
    writer.finish().ok()?;
    (png.len() <= MAX_EXPORT_BYTES as usize && crate::artifacts::png(&png)).then_some(png)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    #[test]
    fn host_rejects_oversized_truncated_or_extra_pixels_from_guest() {
        let mut writer = ZlibEncoder::new(Vec::new(), Compression::fast());
        writer.write_all(&[0; 8]).unwrap();
        let body = writer.finish().unwrap();
        let response =
            |width: u32| [width.to_be_bytes().as_slice(), &1u32.to_be_bytes(), &body].concat();
        assert!(png_from_pixels(&response(2)).is_some());
        for width in [0, 1, 3, u32::MAX] {
            assert!(png_from_pixels(&response(width)).is_none());
        }
        let mut trailing = response(2);
        trailing.push(1);
        assert!(png_from_pixels(&trailing).is_none());
    }
}
