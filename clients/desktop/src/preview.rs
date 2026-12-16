use super::live::{RELAY_SUBSCRIBE_TIMEOUT, before_deadline};
#[cfg(unix)]
use super::live::{RPC_TIMEOUT, open_socket};
use super::{Link, Reply, TransportError, WireString, check_line, io_error};
use crate::model::parse_object;
use base64::{Engine, engine::general_purpose::STANDARD};
use gpui::RenderImage;
use image::{DynamicImage, ImageDecoder, Limits, codecs::png::PngDecoder};
use serde::Deserialize;
use smol::{
    future,
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
};
use std::{
    fmt,
    future::Future,
    io::Cursor,
    sync::Arc,
    time::{Duration, Instant},
};

const ID: &str = "easl-viewer-image";
// The daemon only sends a PNG smaller than its 4 MiB source limit.
const MAX_PNG: usize = 4 * 1024 * 1024;
const MAX_BASE64: usize = MAX_PNG.div_ceil(3) * 4;
const MAX_LINE: usize = MAX_BASE64 + 16 * 1024;
const MAX_SIDE: u32 = 2048;

#[derive(Debug)]
pub enum PreviewError {
    Transport(TransportError),
    Invalid(&'static str),
}

impl From<TransportError> for PreviewError {
    fn from(error: TransportError) -> Self {
        Self::Transport(error)
    }
}

impl fmt::Display for PreviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(error) => error.fmt(f),
            Self::Invalid(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for PreviewError {}

/// Run on a background executor. A separate connection keeps preview reads and large replies
/// out of the board and terminal links. Cancellation lets the relay reap normally.
pub async fn image_preview(
    link: &Link,
    board: &str,
    opening: &str,
    id: &str,
    rev: u64,
    max_pixels: u32,
    cancel: impl Future<Output = ()> + Send,
) -> Result<Option<Arc<RenderImage>>, PreviewError> {
    let mut request = serde_json::to_vec(&serde_json::json!({
        "id": ID, "method": "image.preview", "params": {
            "id": id, "board": board, "opening": opening, "rev": rev, "maxPixels": max_pixels,
        }
    }))
    .map_err(TransportError::Json)?;
    request.push(b'\n');
    let mut line = Vec::new();
    let stop = async {
        cancel.await;
        Ok(())
    };
    match link {
        #[cfg(unix)]
        Link::Socket(socket) => {
            future::or(stop, async {
                let stream = open_socket(socket, RPC_TIMEOUT).await?;
                exchange(stream, &request, &mut line, RPC_TIMEOUT).await
            })
            .await?
        }
        Link::Relay(relay) => {
            relay
                .run(|stream| {
                    future::or(
                        stop,
                        exchange(stream, &request, &mut line, RELAY_SUBSCRIBE_TIMEOUT),
                    )
                })
                .await?
        }
    }
    if line.len() > MAX_LINE {
        return Err(TransportError::ReplyTooLarge.into());
    }
    check_line(&line)?;
    let reply: Reply<'_> = parse_object(&line).map_err(TransportError::Json)?;
    let result = reply.rpc_result(ID)?;
    let preview = parse_object(result.get().as_bytes()).map_err(TransportError::Json)?;
    decode(preview, opening, max_pixels)
}

async fn exchange(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    request: &[u8],
    line: &mut Vec<u8>,
    timeout: Duration,
) -> Result<(), TransportError> {
    before_deadline(Instant::now() + timeout, "image.preview", async {
        stream
            .write_all(request)
            .await
            .map_err(io_error("request image preview"))?;
        BufReader::new(stream)
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', line)
            .await
            .map_err(io_error("read image preview"))?;
        Ok(())
    })
    .await
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Preview<'a> {
    Original,
    Preview {
        #[serde(borrow)]
        opening: WireString<'a>,
        width: u32,
        height: u32,
        #[serde(borrow)]
        data: WireString<'a>,
    },
}

fn decode(
    preview: Preview<'_>,
    expected_opening: &str,
    tier: u32,
) -> Result<Option<Arc<RenderImage>>, PreviewError> {
    let Preview::Preview {
        opening,
        width,
        height,
        data,
    } = preview
    else {
        return Ok(None);
    };
    if opening.0 != expected_opening {
        return Err(PreviewError::Invalid(
            "preview belongs to another board opening",
        ));
    }
    let side = tier.min(MAX_SIDE);
    if width == 0 || height == 0 || width.max(height) > side {
        return Err(PreviewError::Invalid("invalid preview dimensions"));
    }
    if data.0.len() > MAX_BASE64 {
        return Err(PreviewError::Invalid("encoded preview is too large"));
    }
    let png = STANDARD
        .decode(data.0.as_bytes())
        .map_err(|_| PreviewError::Invalid("invalid preview base64"))?;
    if png.len() > MAX_PNG {
        return Err(PreviewError::Invalid("decoded PNG is too large"));
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(side);
    limits.max_image_height = Some(side);
    limits.max_alloc = Some(24 * 1024 * 1024);
    let malformed = |_| PreviewError::Invalid("invalid preview PNG");
    let decoder = PngDecoder::with_limits(Cursor::new(png), limits).map_err(malformed)?;
    let rgba_bytes = u64::from(width) * u64::from(height) * 4;
    if decoder.dimensions() != (width, height) || decoder.total_bytes() > rgba_bytes {
        return Err(PreviewError::Invalid(
            "PNG does not fit its preview dimensions",
        ));
    }
    let mut pixels = DynamicImage::from_decoder(decoder)
        .map_err(malformed)?
        .into_rgba8();
    if pixels.len() as u64 != rgba_bytes {
        return Err(PreviewError::Invalid("invalid preview pixel length"));
    }
    // GPUI's polychrome atlas takes straight-alpha BGRA, despite the buffer type's name.
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Ok(Some(Arc::new(RenderImage::new([image::Frame::new(
        pixels,
    )]))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

    fn encoded(width: u32, data: &[u8]) -> Vec<u8> {
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(data, width, 1, ExtendedColorType::Rgba8)
            .unwrap();
        png
    }

    fn result(width: u32, data: &str) -> Preview<'_> {
        Preview::Preview {
            opening: WireString("test".into()),
            width,
            height: 1,
            data: WireString(data.into()),
        }
    }

    #[test]
    fn straight_alpha_bgra_and_opening_guard() {
        let rgba = [
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 127, 13, 17, 19, 0,
        ];
        let source = STANDARD.encode(encoded(4, &rgba));
        let image = decode(result(4, &source), "test", 64).unwrap().unwrap();
        assert_eq!(
            image.as_bytes(0).unwrap(),
            [
                0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 127, 19, 17, 13, 0
            ]
        );
        assert!(decode(result(4, &source), "other", 64).is_err());
    }

    #[test]
    fn rejects_noncanonical_base64_and_malformed_png() {
        for bad in ["Zh==", "Zg", "Zg==\n", "Zg--", "Zg==="] {
            assert!(
                matches!(
                    decode(result(1, bad), "test", 64),
                    Err(PreviewError::Invalid("invalid preview base64"))
                ),
                "{bad:?}"
            );
        }
        let source = encoded(1, &[0, 0, 0, 255]);
        assert!(decode(result(1, &STANDARD.encode(&source[..30])), "test", 64).is_err());
        assert!(decode(result(2, &STANDARD.encode(&source)), "test", 64).is_err());
    }

    #[test]
    fn caps_encoded_decoded_and_pixel_sizes() {
        assert!(matches!(
            decode(result(1, &"A".repeat(MAX_BASE64 + 1)), "test", 64),
            Err(PreviewError::Invalid("encoded preview is too large"))
        ));
        assert!(matches!(
            decode(result(1, &"A".repeat(MAX_BASE64)), "test", 64),
            Err(PreviewError::Invalid("decoded PNG is too large"))
        ));
        let large = encoded(MAX_SIDE + 1, &vec![0; (MAX_SIDE + 1) as usize * 4]);
        let source = STANDARD.encode(large);
        assert!(decode(result(1, &source), "test", MAX_SIDE).is_err());
        assert!(matches!(
            decode(result(MAX_SIDE + 1, &source), "test", MAX_SIDE + 1),
            Err(PreviewError::Invalid("invalid preview dimensions"))
        ));
        let narrow = STANDARD.encode(encoded(65, &[0; 65 * 4]));
        assert!(decode(result(65, &narrow), "test", 64).is_err());
    }
}
