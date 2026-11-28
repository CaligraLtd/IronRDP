use ironrdp_core::{Encode as _, WriteCursor, cast_int, cast_length, invalid_field_err};
use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_graphics::rdp6::{
    ABgrChannels, ARgbChannels, BgrAChannels, BitmapEncodeError, BitmapStreamEncoder, RgbAChannels,
};
use ironrdp_pdu::bitmap::{self, BitmapData, BitmapUpdateData, Compression};
use ironrdp_pdu::geometry::InclusiveRectangle;

use crate::BitmapUpdate;

// PERF: we could also remove the need for this buffer
#[derive(Clone)]
pub(crate) struct BitmapEncoder {
    buffer: Vec<u8>,
}

impl BitmapEncoder {
    pub(crate) fn new() -> Self {
        Self {
            buffer: vec![0; usize::from(u16::MAX)],
        }
    }

    pub(crate) fn encode(&mut self, bitmap: &BitmapUpdate, output: &mut [u8]) -> Result<usize, BitmapEncodeError> {
        let width = bitmap.width.get();
        let Some(padded_width) = width.checked_next_multiple_of(4) else {
            return Err(BitmapEncodeError::Encode(invalid_field_err!(
                "bitmap",
                "Width overflow when aligning to 4"
            )));
        };
        let pad_pixels = usize::from(padded_width - width);

        let bytes_per_pixel = usize::from(bitmap.format.bytes_per_pixel());
        let src_row_len = usize::from(width) * bytes_per_pixel;
        let padded_row_len = usize::from(padded_width) * bytes_per_pixel;
        let chunk_height = (usize::from(u16::MAX) / padded_row_len).max(1);
        let total_rows = usize::from(bitmap.height.get());
        let total_chunks = total_rows.div_ceil(chunk_height);

        let stride = bitmap.stride.get();
        let min_bytes = (total_rows - 1)
            .checked_mul(stride)
            .and_then(|offset| offset.checked_add(src_row_len));
        if stride < src_row_len || min_bytes.is_none_or(|need| bitmap.data.len() < need) {
            return Err(BitmapEncodeError::Encode(invalid_field_err!(
                "bitmap",
                "Bitmap buffer shorter than dimensions and stride"
            )));
        }

        let mut cursor = WriteCursor::new(output);
        let total = cast_int!("chunks length", total_chunks).map_err(BitmapEncodeError::Encode)?;
        BitmapUpdateData::encode_header(total, &mut cursor).map_err(BitmapEncodeError::Encode)?;

        const ZERO_PIXEL: [u8; 4] = [0; 4];
        let pad_pixel = &ZERO_PIXEL[..bytes_per_pixel];

        for i in 0..total_chunks {
            let row_start = i * chunk_height;
            let rows_in_chunk = (total_rows - row_start).min(chunk_height);
            let height: u16 = cast_int!("bitmap height", rows_in_chunk).map_err(BitmapEncodeError::Encode)?;
            let row_start_u16: u16 = cast_int!("chunk top", row_start).map_err(BitmapEncodeError::Encode)?;
            let top = bitmap
                .y
                .checked_add(row_start_u16)
                .ok_or_else(|| BitmapEncodeError::Encode(invalid_field_err!("bitmap", "top overflow")))?;

            let encoder = BitmapStreamEncoder::new(usize::from(padded_width), usize::from(height));

            let len = {
                let pixels = (row_start..row_start + rows_in_chunk)
                    .rev()
                    .flat_map(|row_idx| {
                        let offset = row_idx * stride;
                        let row = &bitmap.data[offset..offset + src_row_len];
                        row.chunks(bytes_per_pixel)
                            .chain(core::iter::repeat_n(pad_pixel, pad_pixels))
                    });

                Self::encode_iter(encoder, bitmap.format, pixels, self.buffer.as_mut_slice())?
            };

            let data = BitmapData {
                rectangle: InclusiveRectangle {
                    left: bitmap.x,
                    top,
                    right: bitmap.x + width - 1,
                    bottom: top + height - 1,
                },
                width: padded_width,
                height,
                bits_per_pixel: (bytes_per_pixel as u16) * 8,
                compression_flags: Compression::BITMAP_COMPRESSION,
                compressed_data_header: Some(bitmap::CompressedDataHeader {
                    main_body_size: cast_length!("main body size", len).map_err(BitmapEncodeError::Encode)?,
                    scan_width: padded_width,
                    uncompressed_size: cast_int!("uncompressed size", usize::from(height) * padded_row_len)
                        .map_err(BitmapEncodeError::Encode)?,
                }),
                bitmap_data: &self.buffer[..len],
            };

            data.encode(&mut cursor).map_err(BitmapEncodeError::Encode)?;
        }

        Ok(cursor.pos())
    }

    fn encode_iter<'a, P>(
        mut encoder: BitmapStreamEncoder,
        format: PixelFormat,
        src: P,
        dst: &mut [u8],
    ) -> Result<usize, BitmapEncodeError>
    where
        P: Iterator<Item = &'a [u8]> + Clone,
    {
        let written = match format {
            PixelFormat::ARgb32 | PixelFormat::XRgb32 => {
                encoder.encode_pixels_stream::<_, ARgbChannels>(src, dst, true)?
            }
            PixelFormat::RgbA32 | PixelFormat::RgbX32 => {
                encoder.encode_pixels_stream::<_, RgbAChannels>(src, dst, true)?
            }
            PixelFormat::ABgr32 | PixelFormat::XBgr32 => {
                encoder.encode_pixels_stream::<_, ABgrChannels>(src, dst, true)?
            }
            PixelFormat::BgrA32 | PixelFormat::BgrX32 => {
                encoder.encode_pixels_stream::<_, BgrAChannels>(src, dst, true)?
            }
        };

        Ok(written)
    }
}

#[cfg(test)]
mod tests {
    use core::num::{NonZeroU16, NonZeroUsize};

    use ironrdp_core::{Decode as _, ReadCursor};
    use ironrdp_graphics::image_processing::PixelFormat;
    use ironrdp_pdu::bitmap::BitmapUpdateData;

    use super::BitmapEncoder;
    use crate::BitmapUpdate;

    #[test]
    fn encodes_non_multiple_of_four_width_with_padding() {
        let width = 1366u16;
        let height = 16u16;
        let stride = usize::from(width) * 4;
        let bitmap = BitmapUpdate {
            x: 10,
            y: 20,
            width: NonZeroU16::new(width).unwrap(),
            height: NonZeroU16::new(height).unwrap(),
            format: PixelFormat::BgrX32,
            data: vec![0x55u8; usize::from(height) * stride].into(),
            stride: NonZeroUsize::new(stride).unwrap(),
        };

        let mut encoder = BitmapEncoder::new();
        let mut out = vec![0u8; 256 * 1024];
        let written = encoder.encode(&bitmap, &mut out).unwrap();
        let decoded = BitmapUpdateData::decode(&mut ReadCursor::new(&out[..written])).unwrap();
        assert!(!decoded.rectangles.is_empty());
        for rect in &decoded.rectangles {
            assert_eq!(rect.width, 1368);
            assert_eq!(rect.rectangle.left, 10);
            assert_eq!(rect.rectangle.right, 10 + width - 1);
        }
    }

    #[test]
    fn encodes_single_row_unpadded_sub_slice() {
        let full_width = 16u16;
        let stride = usize::from(full_width) * 4;
        let full = BitmapUpdate {
            x: 0,
            y: 0,
            width: NonZeroU16::new(full_width).unwrap(),
            height: NonZeroU16::new(4).unwrap(),
            format: PixelFormat::BgrX32,
            data: vec![0xAAu8; 4 * stride].into(),
            stride: NonZeroUsize::new(stride).unwrap(),
        };
        // A 1-row partial-width sub-tile has data.len() == 5 * 4 < stride.
        let sub = full
            .sub(3, 2, NonZeroU16::new(5).unwrap(), NonZeroU16::new(1).unwrap())
            .unwrap();
        assert!(sub.data.len() < sub.stride.get());

        let mut encoder = BitmapEncoder::new();
        let mut out = vec![0u8; 64 * 1024];
        let written = encoder.encode(&sub, &mut out).unwrap();
        let decoded = BitmapUpdateData::decode(&mut ReadCursor::new(&out[..written])).unwrap();
        assert_eq!(decoded.rectangles.len(), 1);
        let rect = &decoded.rectangles[0];
        assert_eq!(rect.width, 8);
        assert_eq!(rect.height, 1);
        assert_eq!(rect.rectangle.left, 3);
        assert_eq!(rect.rectangle.top, 2);
        assert_eq!(rect.rectangle.right, 7);
        assert_eq!(rect.rectangle.bottom, 2);
    }
}
