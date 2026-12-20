use std::{io::Cursor, sync::Arc};

use gpui::RenderImage;
use image::{
    DynamicImage, ImageDecoder, ImageFormat, Limits, RgbaImage,
    codecs::{jpeg::JpegDecoder, png::PngDecoder},
};
use oxideav_h264::{
    CODEC_ID_STR, h264_decoder::H264CodecDecoder, nal::parse_nal_unit,
    oxideav_core::{
        CodecId, CodecParameters, ColorRange, Error as CodecError, Frame, MatrixCoefficients,
        Packet as CodecPacket, PixelFormat, TimeBase, VideoFrame, VideoPlane, registry::Decoder as _,
    },
    pps::Pps, sps::Sps,
};
use serde::Deserialize;

use crate::TransportError;

const MAX_PIXELS: u32 = 4_000_000;
const MAX_REFERENCE_PIXELS: u32 = 16_000_000;
const MAX_STILL_BYTES: usize = 16 * 1024 * 1024;
const MAX_MOTION_BYTES: usize = 48 * 1024;
const MAX_REFRESH_BYTES: usize = 576 * 1024;
const BAD_SIZE: TransportError = TransportError::InvalidReply("invalid surface raster dimensions");
const BAD_STILL: TransportError = TransportError::InvalidReply("invalid surface image");
const BAD_PACKET: TransportError = TransportError::InvalidReply("invalid ESV1 packet");
const BAD_VIDEO: TransportError = TransportError::InvalidReply("invalid surface H.264 frame");
const UNSUPPORTED_PROFILE: TransportError =
    TransportError::InvalidReply("unsupported surface H.264 profile");

#[derive(Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Format {
    Jpeg,
    Png,
    H264,
}

#[derive(Default)]
pub(super) struct Decoder {
    video: Option<Video>,
    annex_b: Vec<u8>,
}

struct Video {
    decoder: H264CodecDecoder,
    parameters: [Box<[u8]>; 2],
    raster: [u32; 2],
}

impl Decoder {
    pub(super) fn decode(
        &mut self,
        format: Format,
        data: &[u8],
        raster: [u32; 2],
        canvas: Option<[u32; 2]>,
        reset: bool,
    ) -> Result<Arc<RenderImage>, TransportError> {
        if reset {
            self.video = None;
        }
        let canvas = canvas.unwrap_or(raster);
        if !valid_dimensions(raster) || !valid_dimensions(canvas) {
            if format == Format::H264 {
                self.video = None;
            }
            return Err(BAD_SIZE);
        }
        let pixels = match format {
            Format::Jpeg => still(data, raster, ImageFormat::Jpeg)?,
            Format::Png => still(data, raster, ImageFormat::Png)?,
            Format::H264 => self.h264(data, raster, canvas)?,
        };
        Ok(Arc::new(RenderImage::new([image::Frame::new(pixels)])))
    }

    fn h264(
        &mut self,
        data: &[u8],
        raster: [u32; 2],
        canvas: [u32; 2],
    ) -> Result<RgbaImage, TransportError> {
        let previous = self.video.take();
        let packet = Packet::parse(data).ok_or(BAD_PACKET)?;
        packet.annex_b(&mut self.annex_b).ok_or(BAD_PACKET)?;
        let mut video = if packet.idr {
            drop(previous);
            validate_parameters(packet.parameters, raster)?;
            Video {
                decoder: H264CodecDecoder::new(CodecId::new(CODEC_ID_STR)),
                parameters: packet.parameters.map(Box::from),
                raster,
            }
        } else {
            previous
                .filter(|v| {
                    v.raster == raster
                        && [v.parameters[0].as_ref(), v.parameters[1].as_ref()] == packet.parameters
                })
                .ok_or(TransportError::InvalidReply("surface H.264 needs an IDR"))?
        };
        let packet = CodecPacket::new(0, TimeBase::new(1, 1), std::mem::take(&mut self.annex_b));
        let sent = video.decoder.send_packet(&packet);
        self.annex_b = packet.data;
        sent.map_err(|_| BAD_VIDEO)?;
        // ESV1 gives one complete picture with no reordering. In this decoder, flush drains
        // its file-oriented output queue without clearing references for the next picture.
        video.decoder.flush().map_err(|_| BAD_VIDEO)?;
        let Frame::Video(frame) = video.decoder.receive_frame().map_err(|_| BAD_VIDEO)? else {
            return Err(BAD_VIDEO);
        };
        if video.decoder.decode_error_count() != 0
            || !matches!(video.decoder.receive_frame(), Err(CodecError::Eof))
        {
            return Err(BAD_VIDEO);
        }
        let params = video.decoder.output_params().ok_or(BAD_VIDEO)?;
        let [w, h] = raster;
        if (params.width, params.height) != (Some(w), Some(h)) {
            return Err(BAD_SIZE);
        }
        let displayed = if raster == canvas.map(|side| side.next_multiple_of(2).max(16)) {
            canvas
        } else {
            raster
        };
        let pixels = bgra(&frame, params, displayed)?;
        self.video = Some(video);
        Ok(pixels)
    }
}

fn valid_dimensions([w, h]: [u32; 2]) -> bool {
    w != 0 && h != 0 && w <= MAX_PIXELS / h
}

fn still(data: &[u8], [w, h]: [u32; 2], format: ImageFormat) -> Result<RgbaImage, TransportError> {
    if data.is_empty() || data.len() > MAX_STILL_BYTES {
        return Err(BAD_STILL);
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(w);
    limits.max_image_height = Some(h);
    limits.max_alloc = Some(u64::from(MAX_PIXELS) * 8);
    let source = Cursor::new(data);
    let mut pixels = match format {
        ImageFormat::Png => {
            let decoder = PngDecoder::with_limits(source, limits).map_err(|_| BAD_STILL)?;
            still_rgba(decoder, (w, h))?
        }
        ImageFormat::Jpeg => {
            let mut decoder = JpegDecoder::new(source).map_err(|_| BAD_STILL)?;
            decoder.set_limits(limits).map_err(|_| BAD_STILL)?;
            still_rgba(decoder, (w, h))?
        }
        _ => return Err(BAD_STILL),
    };
    // GPUI reads straight-alpha BGRA from its RGBA-typed buffer.
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok(pixels)
}

fn still_rgba(decoder: impl ImageDecoder, size: (u32, u32)) -> Result<RgbaImage, TransportError> {
    if decoder.dimensions() != size {
        return Err(BAD_SIZE);
    }
    Ok(DynamicImage::from_decoder(decoder)
        .map_err(|_| BAD_STILL)?
        .into_rgba8())
}

fn bgra(
    frame: &VideoFrame,
    params: CodecParameters,
    [width, height]: [u32; 2],
) -> Result<RgbaImage, TransportError> {
    let (sx, sy) = match params.pixel_format {
        Some(PixelFormat::Yuv420P) => (1, 1),
        Some(PixelFormat::Yuv422P) => (1, 0),
        Some(PixelFormat::Yuv444P) => (0, 0),
        _ => return Err(UNSUPPORTED_PROFILE),
    };
    let [y, u, v] = frame.image_planes() else {
        return Err(BAD_VIDEO);
    };
    let (w, h) = (width as usize, height as usize);
    let (cw, ch) = (w.div_ceil(1 << sx), h.div_ceil(1 << sy));
    if !plane_fits(y, w, h) || !plane_fits(u, cw, ch) || !plane_fits(v, cw, ch) {
        return Err(BAD_SIZE);
    }

    let matrix = params.color_signal.matrix;
    let full = params.color_signal.range == ColorRange::Full;
    let (offset, gain) = if full { (0, 256) } else { (16, 298) };
    // H.273 YCbCr gains scaled by 256. Use BT.601 when the matrix is unspecified.
    let [ub, ug, vg, vr] = match (matrix, full) {
        (MatrixCoefficients::BT709, false) => [541, -55, -136, 459],
        (MatrixCoefficients::BT709, true) => [475, -48, -120, 403],
        (MatrixCoefficients::BT2020_NCL, false) => [548, -48, -167, 430],
        (MatrixCoefficients::BT2020_NCL, true) => [482, -42, -146, 377],
        (_, false) => [516, -100, -208, 409],
        (_, true) => [454, -88, -183, 359],
    };
    let scale = |n: u8| (i32::from(n) - offset) * gain;
    let byte = |n: i32| ((n + 128) >> 8).clamp(0, 255) as u8;
    let mut pixels = RgbaImage::new(width, height);
    for (row, output) in pixels.chunks_exact_mut(w * 4).enumerate() {
        let y = &y.data[row * y.stride..][..w];
        let u = &u.data[(row >> sy) * u.stride..][..cw];
        let v = &v.data[(row >> sy) * v.stride..][..cw];
        for (x, (luma, bgra)) in y.iter().zip(output.as_chunks_mut::<4>().0).enumerate() {
            let (u, v) = (u[x >> sx], v[x >> sx]);
            let y = scale(*luma);
            let pixel = if matrix == MatrixCoefficients::IDENTITY {
                [byte(scale(u)), byte(y), byte(scale(v)), 255]
            } else {
                let u = i32::from(u) - 128;
                let v = i32::from(v) - 128;
                [
                    byte(y + ub * u),
                    byte(y + ug * u + vg * v),
                    byte(y + vr * v),
                    255,
                ]
            };
            *bgra = pixel;
        }
    }
    Ok(pixels)
}

fn plane_fits(plane: &VideoPlane, width: usize, height: usize) -> bool {
    plane.stride >= width
        && (height - 1)
            .checked_mul(plane.stride)
            .and_then(|start| start.checked_add(width))
            .is_some_and(|end| end <= plane.data.len())
}

struct Packet<'a> {
    parameters: [&'a [u8]; 2],
    sample: &'a [u8],
    idr: bool,
}

impl<'a> Packet<'a> {
    fn parse(data: &'a [u8]) -> Option<Self> {
        let (header, rest) = data.split_first_chunk::<10>()?;
        let [b'E', b'S', b'V', b'1', idr @ 0..=1, 4, s0, s1, p0, p1] = *header else {
            return None;
        };
        let idr = idr == 1;
        let limit = if idr {
            MAX_REFRESH_BYTES
        } else {
            MAX_MOTION_BYTES
        };
        if data.len() > limit {
            return None;
        }
        let (sps, rest) = rest.split_at_checked(u16::from_be_bytes([s0, s1]).into())?;
        let (pps, sample) = rest.split_at_checked(u16::from_be_bytes([p0, p1]).into())?;
        if sps.len() < 4 || pps.len() < 2 || nal_kind(sps)? != 7 || nal_kind(pps)? != 8 {
            return None;
        }
        Some(Self {
            parameters: [sps, pps],
            sample,
            idr,
        })
    }

    fn annex_b(&self, out: &mut Vec<u8>) -> Option<()> {
        let mut sample = self.sample;
        let mut picture = false;
        out.clear();
        out.reserve(
            sample.len()
                + if self.idr {
                    self.parameters.iter().map(|nal| 4 + nal.len()).sum()
                } else {
                    0
                },
        );
        if self.idr {
            for nal in self.parameters {
                append_nal(out, nal);
            }
        }
        while !sample.is_empty() {
            let (length, rest) = sample.split_first_chunk::<4>()?;
            let (nal, rest) = rest.split_at_checked(u32::from_be_bytes(*length) as usize)?;
            match nal_kind(nal)? {
                1 if !self.idr => picture = true,
                5 if self.idr => picture = true,
                6 | 9 | 12 => (),
                _ => return None,
            }
            append_nal(out, nal);
            sample = rest;
        }
        picture.then_some(())
    }
}

fn nal_kind(nal: &[u8]) -> Option<u8> {
    let header = *nal.first()?;
    // An embedded start code could smuggle an unchecked NAL into the Annex B stream.
    (header & 0x80 == 0 && !nal.windows(3).any(|bytes| bytes == [0, 0, 1]))
        .then_some(header & 0x1f)
}

fn append_nal(out: &mut Vec<u8>, nal: &[u8]) {
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(nal);
}

fn validate_parameters([sps, pps]: [&[u8]; 2], [w, h]: [u32; 2]) -> Result<(), TransportError> {
    let sps_nal = parse_nal_unit(sps).map_err(|_| BAD_PACKET)?;
    let sps = Sps::parse(&sps_nal.rbsp).map_err(|_| BAD_VIDEO)?;
    if !sps.frame_mbs_only_flag
        || sps.bit_depth_luma_minus8 != 0
        || sps.bit_depth_chroma_minus8 != 0
        || sps.chroma_format_idc == 0
    {
        return Err(UNSUPPORTED_PROFILE);
    }
    let coded = [sps.pic_width_in_mbs() * 16, sps.frame_height_in_mbs() * 16];
    let excessive_buffering = sps
        .vui
        .as_ref()
        .and_then(|vui| vui.bitstream_restriction.as_ref())
        .is_some_and(|r| r.max_dec_frame_buffering > 16 || r.max_num_reorder_frames > 16);
    // A raster at the pixel cap can still need padding to whole macroblocks.
    if (!valid_dimensions(coded) && coded != [w, h].map(|side| side.next_multiple_of(16)))
        || sps.cropped_dimensions() != (w, h)
        || sps.max_num_ref_frames > MAX_REFERENCE_PIXELS / coded[0] / coded[1]
        || excessive_buffering
    {
        return Err(BAD_SIZE);
    }
    let pps_nal = parse_nal_unit(pps).map_err(|_| BAD_PACKET)?;
    let pps = Pps::parse_with_chroma_format(&pps_nal.rbsp, sps.chroma_format_idc)
        .map_err(|_| BAD_VIDEO)?;
    if pps.seq_parameter_set_id != sps.seq_parameter_set_id {
        return Err(BAD_VIDEO);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::DevicePixels;
    use image::{
        ExtendedColorType, ImageEncoder,
        codecs::{jpeg::JpegEncoder, png::PngEncoder},
    };

    const IDR: &[u8] = include_bytes!("../tests/surface-idr.esv1");
    const PREDICTED: &[u8] = include_bytes!("../tests/surface-predicted.esv1");
    const NEXT_IDR: &[u8] = include_bytes!("../tests/surface-next-idr.esv1");
    const RASTER: [u32; 2] = [32, 18];

    #[test]
    fn stills_decode_as_bgra_and_must_match_the_wire_dimensions() {
        let mut decoder = Decoder::default();
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(
                &[201, 52, 17, 44, 9, 20, 30, 255],
                2,
                1,
                ExtendedColorType::Rgba8,
            )
            .unwrap();
        let image = decoder
            .decode(Format::Png, &png, [2, 1], None, false)
            .unwrap();
        assert_eq!(
            image.as_bytes(0),
            Some(&[17, 52, 201, 44, 30, 20, 9, 255][..])
        );
        assert!(
            decoder
                .decode(Format::Png, &png, [2, 2], None, false)
                .is_err()
        );

        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, 95)
            .encode(&[220, 24, 18].repeat(64), 8, 8, ExtendedColorType::Rgb8)
            .unwrap();
        let image = decoder
            .decode(Format::Jpeg, &jpeg, [8, 8], None, false)
            .unwrap();
        assert_color(image.as_bytes(0).unwrap(), 2);
        assert!(
            decoder
                .decode(Format::Jpeg, &jpeg, [1, 8], None, false)
                .is_err()
        );
    }

    #[test]
    fn h264_references_reset_on_supersession_and_each_idr() {
        let mut decoder = Decoder::default();
        assert!(
            decoder
                .decode(Format::H264, PREDICTED, RASTER, None, false)
                .is_err()
        );
        let image = decoder
            .decode(Format::H264, IDR, RASTER, Some([31, 17]), false)
            .unwrap();
        assert_eq!(image.size(0).width, DevicePixels(31));
        assert_eq!(image.size(0).height, DevicePixels(17));
        let bgra = image.as_bytes(0).unwrap();
        assert_color(bgra, 2);
        assert_color(&bgra[(15 * 31 + 29) * 4..], 2);
        assert!(bgra[(16 * 31) * 4..][..3].iter().all(|&c| c > 180));

        let image = decoder
            .decode(Format::H264, PREDICTED, RASTER, None, false)
            .unwrap();
        let bgra = image.as_bytes(0).unwrap();
        assert_color(bgra, 1);
        assert_color(&bgra[24 * 4..], 2);
        let image = decoder
            .decode(Format::H264, NEXT_IDR, RASTER, None, false)
            .unwrap();
        assert_color(image.as_bytes(0).unwrap(), 0);
        assert!(
            decoder
                .decode(Format::H264, PREDICTED, RASTER, None, true)
                .is_err()
        );
        let image = decoder
            .decode(Format::H264, IDR, RASTER, None, true)
            .unwrap();
        assert_color(image.as_bytes(0).unwrap(), 2);
    }

    #[test]
    fn rejects_inconsistent_dimensions_and_invalid_esv1_samples() {
        let mut decoder = Decoder::default();
        for raster in [[32, 20], [2001, 2000]] {
            assert!(decoder.decode(Format::H264, IDR, raster, None, false).is_err());
        }
        let mut invalid = IDR.to_vec();
        invalid[4] = 0;
        for packet in [invalid.as_slice(), &IDR[..IDR.len() - 1]] {
            assert!(decoder.decode(Format::H264, packet, RASTER, None, false).is_err());
        }
    }

    #[test]
    fn high444_preserves_pixel_chroma_and_prediction() {
        let mut decoder = Decoder::default();
        let idr = include_bytes!("../tests/surface-high444.esv1");
        let predicted = include_bytes!("../tests/surface-high444-predicted.esv1");
        let first = decoder
            .decode(Format::H264, idr, RASTER, None, false)
            .unwrap();
        let bgra = first.as_bytes(0).unwrap();
        assert_color(bgra, 2);
        assert_color(&bgra[4..], 0);
        assert_color(&bgra[10 * 4..], 2);
        let next = decoder
            .decode(Format::H264, predicted, RASTER, None, false)
            .unwrap();
        let bgra = next.as_bytes(0).unwrap();
        assert_color(bgra, 2);
        assert_color(&bgra[4..], 0);
        assert_color(&bgra[10 * 4..], 1);
    }

    fn assert_color(bgra: &[u8], dominant: usize) {
        let pixel = &bgra[..4];
        assert!(pixel[dominant] > 170, "{pixel:?}");
        assert!(
            pixel[..3]
                .iter()
                .enumerate()
                .all(|(i, &c)| i == dominant || c < 100),
            "{pixel:?}"
        );
        assert_eq!(pixel[3], 255);
    }
}
