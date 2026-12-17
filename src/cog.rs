use crate::Error;
use crate::geotiff::{
    ByteOrder, Complex, F64Sample, GT_RASTER_TYPE_KEY, GeoKeyDirectory, GeoTiffMetadata, Nodata,
    RASTER_PIXEL_IS_POINT, Sample, SampleFormat, geo_metadata, pixel_is_area_keys, sample_nodata,
};
use std::io;

pub trait RangeRead {
    fn read_range(&self, offset: u64, len: u64) -> Result<Vec<u8>, Error>;

    fn read_ranges(&self, ranges: &[(u64, u64)]) -> Result<Vec<Vec<u8>>, Error> {
        ranges
            .iter()
            .map(|&(offset, len)| self.read_range(offset, len))
            .collect()
    }
}

fn checked_range(offset: u64, len: u64, data_len: u64) -> Result<std::ops::Range<u64>, Error> {
    offset
        .checked_add(len)
        .filter(|&end| end <= data_len)
        .map(|end| offset..end)
        .ok_or_else(|| {
            Error::Format(format!(
                "range of {len} bytes from {offset} beyond end of data ({data_len} bytes)"
            ))
        })
}

#[cfg(any(unix, windows))]
fn zeroed_file_buffer(file: &std::fs::File, offset: u64, len: u64) -> Result<Vec<u8>, Error> {
    checked_range(offset, len, file.metadata()?.len())?;
    Ok(vec![0u8; len as usize])
}

#[cfg(any(unix, windows))]
impl RangeRead for std::fs::File {
    #[cfg(unix)]
    fn read_range(&self, offset: u64, len: u64) -> Result<Vec<u8>, Error> {
        use std::os::unix::fs::FileExt;
        let mut buf = zeroed_file_buffer(self, offset, len)?;
        self.read_exact_at(&mut buf, offset)?;
        Ok(buf)
    }

    #[cfg(windows)]
    fn read_range(&self, offset: u64, len: u64) -> Result<Vec<u8>, Error> {
        use std::os::windows::fs::FileExt;
        let mut buf = zeroed_file_buffer(self, offset, len)?;
        let mut filled = 0;
        while filled < buf.len() {
            let read = self.seek_read(&mut buf[filled..], offset + filled as u64)?;
            if read == 0 {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
            }
            filled += read;
        }
        Ok(buf)
    }
}

impl RangeRead for &[u8] {
    fn read_range(&self, offset: u64, len: u64) -> Result<Vec<u8>, Error> {
        let range = checked_range(offset, len, self.len() as u64)?;
        Ok(self[range.start as usize..range.end as usize].to_vec())
    }
}

#[derive(Debug, Clone)]
pub struct CogLevel {
    pub width: usize,
    pub height: usize,
    pub tile_width: usize,
    pub tile_height: usize,
    pub pixel_width: f64,
    pub pixel_height: f64,
    pub samples: usize,
    tile_offsets: Vec<u64>,
    tile_byte_counts: Vec<u64>,
    compression: u16,
    predictor: u16,
    bits: u32,
    format: u32,
    nodata: Option<Nodata>,
    palette: Option<Vec<[u16; 3]>>,
    mask: Option<LevelMask>,
    file: usize,
    striped: bool,
    band_interleaved: bool,
    south_up: bool,
    jpeg: Option<JpegBlocks>,
    fax: Option<hayro_ccitt::DecodeSettings>,
    lerc: Option<LercBlocks>,
    byte_order: ByteOrder,
}

#[derive(Debug, Clone)]
struct JpegBlocks {
    // tiff JPEGTables without its EOI marker, the jpeg tables missing from every gdal block
    tables: Vec<u8>,
    encoded_colour: JpegColour,
}

#[derive(Debug, Clone, Copy)]
enum LercBlocks {
    Bare,
    Deflate,
    Zstd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JpegColour {
    Grey,
    Rgb,
    YCbCr,
}

impl CogLevel {
    fn tiles_across(&self) -> usize {
        self.width.div_ceil(self.tile_width)
    }

    fn block_planes(&self) -> usize {
        if self.band_interleaved {
            self.samples
        } else {
            1
        }
    }

    fn block_samples(&self) -> usize {
        self.samples / self.block_planes()
    }

    fn block_row_bytes(&self) -> usize {
        packed_row_bytes(self.tile_width * self.block_samples(), self.bits)
    }

    fn block_bytes(&self) -> usize {
        self.block_row_bytes() * self.tile_height
    }

    fn stored_rows(&self, tile_row: usize) -> usize {
        if !self.striped {
            return self.tile_height;
        }
        // libtiff writes the last strip with only the rows left in the image
        self.tile_height
            .min(self.height - tile_row * self.tile_height)
    }

    pub fn sample_format(&self) -> SampleFormat {
        read_format(self.bits, self.format)
            .expect("parse_layout accepts only bit depth and format pairs read_format names")
    }

    pub fn compression(&self) -> u16 {
        self.compression
    }

    pub fn predictor(&self) -> u16 {
        self.predictor
    }

    pub fn nodata(&self) -> Option<Nodata> {
        self.nodata
    }

    pub fn palette(&self) -> Option<&[[u16; 3]]> {
        self.palette.as_deref()
    }

    pub fn masked(&self) -> bool {
        self.mask.is_some()
    }

    pub fn tiled(&self) -> bool {
        !self.striped
    }

    pub fn south_up(&self) -> bool {
        self.south_up
    }
}

// tiff packs each row of samples narrower than a byte, or of 12 bits, into whole bytes
fn packed_row_bytes(row_samples: usize, bits: u32) -> usize {
    (row_samples * bits as usize).div_ceil(8)
}

fn read_format(bits: u32, format: u32) -> Option<SampleFormat> {
    match (format, bits) {
        // gdal NBITS packs unsigned samples, read widened to the next whole type as gdal reads them
        (1, 1..=7) => Some(SampleFormat::U8),
        (1, 9..=15) => Some(SampleFormat::U16),
        (1, 17..=31) => Some(SampleFormat::U32),
        (3, 16) => Some(SampleFormat::F32),
        _ => SampleFormat::from_tiff(u16::try_from(bits).ok()?, u16::try_from(format).ok()?),
    }
}

fn unread_layout(bits: u32, format: u32) -> String {
    // tiff SampleFormat 5 and 6 are complex integer and complex float, two parts per sample
    let name = match (format, bits) {
        (5, _) => format!("CInt{}", bits / 2),
        (6, _) => format!("CFloat{}", bits / 2),
        _ => format!("{bits} bit samples of SampleFormat {format}"),
    };
    format!("unsupported sample layout: {name} samples are not read")
}

#[derive(Debug, Clone)]
enum LevelMask {
    Internal(TransparencyMask),
    External(Box<CogLevel>),
}

#[derive(Debug, Clone)]
struct TransparencyMask {
    width: usize,
    height: usize,
    tile_width: usize,
    tile_height: usize,
    tile_offsets: Vec<u64>,
    tile_byte_counts: Vec<u64>,
    compression: u16,
    bits: u32,
}

pub struct CogReader<R: RangeRead> {
    files: Vec<R>,
    levels: Vec<CogLevel>,
    georeferencing: Georeferencing,
    geo_keys: GeoKeyDirectory,
    rpc_coefficient_values: Option<Vec<f64>>,
}

struct IfdEntry {
    tag: u16,
    kind: u16,
    count: u64,
    // tiff keeps a value that fits in the entry's last 4 bytes, 8 in bigtiff, there in place of an offset
    field: [u8; 8],
}

impl IfdEntry {
    fn integer_width(&self) -> Result<usize, Error> {
        // libtiff writes TileByteCounts as SHORT for deflate tiles under 6553 uncompressed bytes
        match self.kind {
            3 => Ok(2),
            4 => Ok(4),
            16 => Ok(8),
            other => Err(Error::Unsupported(format!(
                "tag {} has tiff type {other}, expected SHORT, LONG or LONG8",
                self.tag
            ))),
        }
    }
}

struct Ifd {
    entries: Vec<IfdEntry>,
    bigtiff: bool,
    byte_order: ByteOrder,
}

impl Ifd {
    fn read<R: RangeRead>(
        source: &R,
        at: u64,
        bigtiff: bool,
        byte_order: ByteOrder,
    ) -> Result<(Self, u64), Error> {
        // bigtiff counts entries in 8 bytes, takes 20 per entry and 8 for the next ifd offset
        let (count_bytes, entry_bytes, next_bytes) = if bigtiff {
            (8u64, 20u64, 8u64)
        } else {
            (2, 12, 4)
        };
        let count = byte_order.unsigned(&source.read_range(at, count_bytes)?);
        // libtiff refuses directories of more than 4096 entries as not a valid ifd offset
        if count > 4096 {
            return Err(Error::Format(format!(
                "ifd at byte {at} lists {count} entries, and libtiff reads at most 4096"
            )));
        }
        let listed_bytes = count * entry_bytes;
        let (listed, next) = match source.read_range(at + count_bytes, listed_bytes + next_bytes) {
            Ok(mut block) => {
                let next = byte_order.unsigned(&block.split_off(listed_bytes as usize));
                (block, next)
            }
            Err(Error::Io(err)) => return Err(Error::Io(err)),
            // libtiff TIFFFetchDirectory reads an ifd whose next ifd offset is cut off by the end of the file as the last ifd
            Err(_) => (source.read_range(at + count_bytes, listed_bytes)?, 0),
        };
        let entries = listed
            .chunks_exact(entry_bytes as usize)
            .map(|entry| {
                let (count, value) = if bigtiff {
                    (&entry[4..12], &entry[12..20])
                } else {
                    (&entry[4..8], &entry[8..12])
                };
                let mut field = [0u8; 8];
                field[..value.len()].copy_from_slice(value);
                IfdEntry {
                    tag: byte_order.unsigned(&entry[0..2]) as u16,
                    kind: byte_order.unsigned(&entry[2..4]) as u16,
                    count: byte_order.unsigned(count),
                    field,
                }
            })
            .collect();
        Ok((
            Ifd {
                entries,
                bigtiff,
                byte_order,
            },
            next,
        ))
    }

    fn entry(&self, tag: u16) -> Option<&IfdEntry> {
        self.entries.iter().find(|entry| entry.tag == tag)
    }

    fn bytes<R: RangeRead>(&self, source: &R, entry: &IfdEntry) -> Result<Vec<u8>, Error> {
        // tiff type codes: BYTE 1, ASCII 2, SHORT 3, LONG 4, RATIONAL 5, DOUBLE 12, LONG8 16
        let width: u64 = match entry.kind {
            1 | 2 | 6 | 7 => 1,
            3 | 8 => 2,
            4 | 9 | 11 | 13 => 4,
            5 | 10 | 12 | 16 | 17 | 18 => 8,
            other => {
                return Err(Error::Unsupported(format!(
                    "tag {} has unknown tiff type {other}",
                    entry.tag
                )));
            }
        };
        let length = width.checked_mul(entry.count).ok_or_else(|| {
            Error::Format(format!(
                "tag {} counts {} values, more bytes than a file holds",
                entry.tag, entry.count
            ))
        })?;
        let field_bytes = if self.bigtiff { 8 } else { 4 };
        if length <= field_bytes {
            return Ok(entry.field[..length as usize].to_vec());
        }
        let offset = self
            .byte_order
            .unsigned(&entry.field[..field_bytes as usize]);
        source.read_range(offset, length)
    }

    fn integers<R: RangeRead>(&self, source: &R, tag: u16) -> Result<Vec<u64>, Error> {
        let Some(entry) = self.entry(tag) else {
            return Ok(Vec::new());
        };
        let width = entry.integer_width()?;
        Ok(self
            .bytes(source, entry)?
            .chunks_exact(width)
            .map(|value| self.byte_order.unsigned(value))
            .collect())
    }

    fn integer(&self, tag: u16, default: u64) -> Result<u64, Error> {
        let Some(entry) = self.entry(tag) else {
            return Ok(default);
        };
        if entry.count != 1 {
            return Err(Error::Unsupported(format!(
                "tag {tag} holds {} values, and CogReader reads one",
                entry.count
            )));
        }
        Ok(self
            .byte_order
            .unsigned(&entry.field[..entry.integer_width()?]))
    }
}

fn parse_mask_ifd<R: RangeRead>(source: &R, ifd: &Ifd) -> Result<TransparencyMask, Error> {
    let samples = ifd.integer(277, 1)?;
    let bits = ifd.integer(258, 1)?;
    let compression = ifd.integer(259, 1)?;
    let predictor = ifd.integer(317, 1)?;
    let fill_order = ifd.integer(266, 1)?;
    // gdal CreateMaskBand only writes one sample with no predictor and the default fill order
    let supported = samples == 1
        && matches!(bits, 1 | 8)
        && matches!(compression, 1 | 8)
        && predictor == 1
        && fill_order == 1;
    if !supported {
        return Err(Error::Format(format!(
            "transparency mask ifd has {samples} samples of {bits} bits, compression \
             {compression}, predictor {predictor} and fill order {fill_order}, and CogReader \
             reads one 1 or 8 bit sample, uncompressed or deflate, with no predictor and fill \
             order 1"
        )));
    }
    let width = ifd.integer(256, 0)? as usize;
    let height = ifd.integer(257, 0)? as usize;
    let striped = ifd.entry(322).is_none() && ifd.entry(323).is_none();
    // gdal writes the mask of a striped image in strips of the image's RowsPerStrip
    let (tile_width, tile_height, offsets_tag, byte_counts_tag) = match striped {
        true => {
            let rows_per_strip = ifd.integer(278, u64::from(u32::MAX))?;
            (width, rows_per_strip.min(height as u64) as usize, 273, 279)
        }
        false => (
            ifd.integer(322, 0)? as usize,
            ifd.integer(323, 0)? as usize,
            324,
            325,
        ),
    };
    Ok(TransparencyMask {
        width,
        height,
        tile_width,
        tile_height,
        tile_offsets: ifd.integers(source, offsets_tag)?,
        tile_byte_counts: ifd.integers(source, byte_counts_tag)?,
        compression: compression as u16,
        bits: bits as u32,
    })
}

fn attach_masks(levels: &mut [CogLevel], masks: Vec<TransparencyMask>) -> Result<(), Error> {
    if !masks.is_empty() && masks.len() != levels.len() {
        return Err(Error::Format(format!(
            "tiff has {} transparency mask ifds for {} levels, and CogReader applies masks only \
             when every level has one",
            masks.len(),
            levels.len()
        )));
    }
    // gdal cog files list overview mask ifds after every overview image ifd
    for mask in masks {
        let level = levels
            .iter_mut()
            .find(|level| {
                level.mask.is_none() && level.width == mask.width && level.height == mask.height
            })
            .ok_or_else(|| {
                Error::Format(format!(
                    "transparency mask ifd of {}x{} pixels matches no image level",
                    mask.width, mask.height
                ))
            })?;
        let tiles = level.tiles_across() * level.height.div_ceil(level.tile_height);
        let same_tiles = mask.tile_width == level.tile_width
            && mask.tile_height == level.tile_height
            && mask.tile_offsets.len() == tiles
            && mask.tile_byte_counts.len() == tiles;
        if !same_tiles {
            return Err(Error::Format(format!(
                "transparency mask ifd of {}x{} pixels does not share the tile grid of its level",
                mask.width, mask.height
            )));
        }
        level.mask = Some(LevelMask::Internal(mask));
    }
    Ok(())
}

fn decompressed_tile(compression: u16, bytes: Vec<u8>, expected: usize) -> Result<Vec<u8>, Error> {
    let raw = match compression {
        // gdal fills strips nothing wrote at full strip height when it closes a file, and libtiff reads only the bytes it needs
        1 => {
            let mut bytes = bytes;
            bytes.truncate(expected);
            bytes
        }
        5 => weezl::decode::Decoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
            .decode(&bytes)
            .map_err(|error| Error::Format(format!("lzw tile: {error}")))?,
        8 => {
            use std::io::Read;
            let mut out = Vec::with_capacity(expected);
            // deflate streams of a few kilobytes inflate to gigabytes
            flate2::read::ZlibDecoder::new(bytes.as_slice())
                .take(expected as u64 + 1)
                .read_to_end(&mut out)?;
            out
        }
        // libtiff COMPRESSION_ZSTD
        50000 => {
            let mut out = Vec::with_capacity(expected);
            ruzstd::decoding::FrameDecoder::new()
                .decode_all_to_vec(&bytes, &mut out)
                .map_err(|error| Error::Format(format!("zstd tile: {error}")))?;
            out
        }
        32773 => packbits_decoded(&bytes, expected)?,
        // libtiff COMPRESSION_LZMA writes each block as an xz stream
        34925 => {
            use std::io::Read;
            let mut out = Vec::with_capacity(expected);
            lzma_rust2::XzReader::new(bytes.as_slice(), false)
                .take(expected as u64 + 1)
                .read_to_end(&mut out)
                .map_err(|error| Error::Format(format!("lzma tile: {error}")))?;
            out
        }
        other => return Err(Error::Format(format!("compression {other} unsupported"))),
    };
    checked_length(raw, expected)
}

fn packbits_decoded(bytes: &[u8], expected: usize) -> Result<Vec<u8>, Error> {
    let truncated = || Error::Format("packbits tile ends inside a run".into());
    let mut out = Vec::with_capacity(expected);
    let mut at = 0;
    // libtiff PackBitsDecode stops once the block is full and ignores the bytes after it
    while at < bytes.len() && out.len() < expected {
        let header = bytes[at] as i8;
        at += 1;
        match header {
            0.. => {
                let literal = bytes
                    .get(at..at + header as usize + 1)
                    .ok_or_else(truncated)?;
                out.extend_from_slice(literal);
                at += literal.len();
            }
            // packbits header -128 is a no-op
            -128 => {}
            _ => {
                let value = *bytes.get(at).ok_or_else(truncated)?;
                out.extend(std::iter::repeat_n(
                    value,
                    1 + header.unsigned_abs() as usize,
                ));
                at += 1;
            }
        }
    }
    out.truncate(expected);
    Ok(out)
}

fn checked_length(raw: Vec<u8>, expected: usize) -> Result<Vec<u8>, Error> {
    if raw.len() != expected {
        return Err(Error::Format(format!(
            "tile decoded to {} bytes, expected {expected}",
            raw.len()
        )));
    }
    Ok(raw)
}

fn fax_settings(
    ifd: &Ifd,
    compression: u64,
    columns: usize,
    (bits, samples): (u32, u64),
) -> Result<hayro_ccitt::DecodeSettings, Error> {
    use hayro_ccitt::EncodingMode;
    if (bits, samples) != (1, 1) {
        return Err(Error::Unsupported(format!(
            "ccitt compression with {samples} samples of {bits} bits, and ccitt codes one sample \
             of one bit"
        )));
    }
    // tiff FillOrder 2 stores the leftmost pixel in the least significant bit
    let fill_order = ifd.integer(266, 1)?;
    // tiff T4Options bit 0 marks 2d coding, bit 1 uncompressed mode and bit 2 fill bits before each end of line
    let t4_options = ifd.integer(292, 0)?;
    // tiff T6Options bit 1 marks uncompressed mode
    let t6_options = ifd.integer(293, 0)?;
    let uncompressed_mode = match compression {
        3 => t4_options & 2 != 0,
        4 => t6_options & 2 != 0,
        _ => false,
    };
    if fill_order != 1 || uncompressed_mode {
        return Err(Error::Unsupported(format!(
            "ccitt compression {compression} with FillOrder {fill_order}, T4Options {t4_options} \
             and T6Options {t6_options}, and CogReader reads FillOrder 1 without uncompressed mode"
        )));
    }
    let (encoding, end_of_line, rows_are_byte_aligned) = match compression {
        // tiff compression 2 codes each row in one dimension from a byte boundary, with no end of line codes
        2 => (EncodingMode::Group3_1D, false, true),
        3 if t4_options & 1 != 0 => (EncodingMode::Group3_2D, true, t4_options & 4 != 0),
        3 => (EncodingMode::Group3_1D, true, t4_options & 4 != 0),
        _ => (EncodingMode::Group4, false, false),
    };
    let columns = u32::try_from(columns)
        .map_err(|_| Error::Format(format!("ccitt block is {columns} pixels wide")))?;
    Ok(hayro_ccitt::DecodeSettings {
        columns,
        rows: 0,
        end_of_block: true,
        end_of_line,
        rows_are_byte_aligned,
        encoding,
        strict: true,
        cancel: None,
    })
}

struct PackedRows {
    columns: usize,
    packed: Vec<u8>,
}

impl hayro_ccitt::Decoder for PackedRows {
    fn push_row(&mut self, changes: &[u32]) {
        let row_start = self.packed.len();
        self.packed.resize(row_start + self.columns.div_ceil(8), 0);
        // libtiff fills black runs with one bits whatever the PhotometricInterpretation, and rows start white
        for run in changes.chunks(2) {
            let start = (run[0] as usize).min(self.columns);
            let end = run
                .get(1)
                .map_or(self.columns, |&end| (end as usize).min(self.columns));
            for column in start..end {
                self.packed[row_start + column / 8] |= 0x80 >> (column % 8);
            }
        }
    }
}

fn fax_rows(
    settings: &hayro_ccitt::DecodeSettings,
    block: &[u8],
    rows: usize,
) -> Result<Vec<u8>, Error> {
    let settings = hayro_ccitt::DecodeSettings {
        rows: u32::try_from(rows)
            .map_err(|_| Error::Format(format!("ccitt block has {rows} rows")))?,
        ..settings.clone()
    };
    let mut packed = PackedRows {
        columns: settings.columns as usize,
        packed: Vec::new(),
    };
    hayro_ccitt::decode(block, &mut packed, &settings)
        .map_err(|error| Error::Format(format!("ccitt block: {error}")))?;
    Ok(packed.packed)
}

fn lerc_blocks(parameters: &[u64]) -> Result<LercBlocks, Error> {
    // tiff LercParameters holds the lerc version, then the compression around each blob, none without the tag
    match parameters.get(1).copied().unwrap_or(0) {
        0 => Ok(LercBlocks::Bare),
        1 => Ok(LercBlocks::Deflate),
        2 => Ok(LercBlocks::Zstd),
        other => Err(Error::Format(format!(
            "LercParameters names compression {other} around each blob, and libtiff defines 0 to 2"
        ))),
    }
}

fn lerc_samples(
    l: &CogLevel,
    lerc: LercBlocks,
    block: Vec<u8>,
    rows: usize,
) -> Result<Vec<u8>, Error> {
    use std::io::Read;
    let size = (l.tile_width, rows, l.block_samples());
    // lerc blobs stay under twice their samples, and deflate streams of a few kilobytes inflate to gigabytes
    let blob_limit = 2 * l.block_row_bytes() as u64 * rows as u64 + 4096;
    let blob = match lerc {
        LercBlocks::Bare => block,
        LercBlocks::Deflate => {
            let mut blob = Vec::new();
            flate2::read::ZlibDecoder::new(block.as_slice())
                .take(blob_limit)
                .read_to_end(&mut blob)?;
            blob
        }
        LercBlocks::Zstd => {
            let mut blob = Vec::new();
            ruzstd::decoding::StreamingDecoder::new(block.as_slice())
                .map_err(|error| Error::Format(format!("zstd around lerc blob: {error}")))?
                .take(blob_limit)
                .read_to_end(&mut blob)?;
            blob
        }
    };
    match l.sample_format() {
        SampleFormat::U8 => lerc_values(&blob, size, None, u8::to_le_bytes),
        SampleFormat::I8 => lerc_values(&blob, size, None, i8::to_le_bytes),
        SampleFormat::U16 => lerc_values(&blob, size, None, u16::to_le_bytes),
        SampleFormat::I16 => lerc_values(&blob, size, None, i16::to_le_bytes),
        SampleFormat::U32 => lerc_values(&blob, size, None, u32::to_le_bytes),
        SampleFormat::I32 => lerc_values(&blob, size, None, i32::to_le_bytes),
        // libtiff LERCDecode sets the pixels a float blob's mask marks invalid to NaN
        SampleFormat::F32 => lerc_values(&blob, size, Some(f32::NAN), f32::to_le_bytes),
        SampleFormat::F64 => lerc_values(&blob, size, Some(f64::NAN), f64::to_le_bytes),
        other @ (SampleFormat::I64
        | SampleFormat::U64
        | SampleFormat::CI16
        | SampleFormat::CI32
        | SampleFormat::CF32
        | SampleFormat::CF64) => Err(Error::Unsupported(format!(
            "lerc compression with {} samples, and lerc has no such type",
            other.name()
        ))),
    }
}

fn lerc_values<T: lerc::Sample, const BYTES: usize>(
    blob: &[u8],
    (columns, rows, depth): (usize, usize, usize),
    invalid: Option<T>,
    le_bytes: fn(T) -> [u8; BYTES],
) -> Result<Vec<u8>, Error> {
    let failed = |error: lerc::LercError| Error::Format(format!("lerc blob: {error}"));
    let mut values = vec![T::default(); columns * rows * depth];
    let decoded = match invalid {
        Some(fill) => lerc::decode_into_with_nodata(blob, &mut values, fill).map_err(failed)?,
        None => lerc::decode_into(blob, &mut values).map_err(failed)?,
    };
    let shape = (
        decoded.width as usize,
        decoded.height as usize,
        decoded.depth as usize,
    );
    if shape != (columns, rows, depth) || decoded.bands != 1 {
        return Err(Error::Format(format!(
            "lerc blob holds {} bands of {}x{} pixels of depth {}, and its block is {columns}x{rows} \
             pixels of {depth} samples",
            decoded.bands, shape.0, shape.1, shape.2
        )));
    }
    if invalid.is_none()
        && !decoded
            .valid_masks
            .iter()
            .all(|mask| mask.count_valid() == mask.num_pixels())
    {
        return Err(Error::Unsupported(
            "lerc blob of integer samples marks pixels invalid, and libtiff leaves no value for them"
                .into(),
        ));
    }
    Ok(values.into_iter().flat_map(le_bytes).collect())
}

fn check_block_size(
    codec: &str,
    (columns, rows): (usize, usize),
    (tile_columns, tile_rows): (usize, usize),
) -> Result<(), Error> {
    if (columns, rows) == (tile_columns, tile_rows) {
        return Ok(());
    }
    Err(Error::Format(format!(
        "{codec} block is {columns}x{rows} pixels, and its tile is {tile_columns}x{tile_rows}"
    )))
}

fn jpeg_pixels(
    jpeg: &JpegBlocks,
    block: Vec<u8>,
    tile_size: (usize, usize),
) -> Result<Vec<u8>, Error> {
    if jpeg.tables.is_empty() {
        return decoded_jpeg(block, jpeg.encoded_colour, tile_size);
    }
    let Some(scan) = block.strip_prefix(&[0xFF, 0xD8]) else {
        return Err(Error::Format(
            "jpeg block does not start with an SOI marker".into(),
        ));
    };
    // zune-jpeg and the turbojpeg crate take no separate tables stream, so the tables run on into the block as in image-tiff
    decoded_jpeg(
        [jpeg.tables.as_slice(), scan].concat(),
        jpeg.encoded_colour,
        tile_size,
    )
}

fn jpeg_colour_mismatch(found: impl std::fmt::Debug, encoded_colour: JpegColour) -> Error {
    Error::Format(format!(
        "jpeg block is encoded as {found:?}, and its PhotometricInterpretation declares \
         {encoded_colour:?}"
    ))
}

#[cfg(not(feature = "turbojpeg"))]
fn decoded_jpeg(
    stream: Vec<u8>,
    encoded_colour: JpegColour,
    tile_size: (usize, usize),
) -> Result<Vec<u8>, Error> {
    use zune_jpeg::JpegDecoder;
    use zune_jpeg::errors::DecodeErrors;
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;

    let output_colour = if encoded_colour == JpegColour::Grey {
        ColorSpace::Luma
    } else {
        ColorSpace::RGB
    };
    let options = DecoderOptions::default()
        .jpeg_set_out_colorspace(output_colour)
        // zune-jpeg's default size limit is 16384 pixels, and libtiff writes jpeg up to 65500
        .set_max_width(usize::from(u16::MAX))
        .set_max_height(usize::from(u16::MAX));
    let failed = |error: DecodeErrors| Error::Format(format!("jpeg block: {error}"));
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(stream), options);
    decoder.decode_headers().map_err(failed)?;
    let size = decoder.dimensions().expect("decode_headers succeeded");
    check_block_size("jpeg", size, tile_size)?;
    let found = decoder
        .input_colorspace()
        .expect("decode_headers succeeded");
    let declared = matches!(
        (found, encoded_colour),
        (ColorSpace::Luma, JpegColour::Grey)
            | (ColorSpace::RGB, JpegColour::Rgb)
            | (ColorSpace::YCbCr, JpegColour::YCbCr)
    );
    if !declared {
        return Err(jpeg_colour_mismatch(found, encoded_colour));
    }
    decoder.decode().map_err(failed)
}

#[cfg(feature = "turbojpeg")]
fn decoded_jpeg(
    stream: Vec<u8>,
    encoded_colour: JpegColour,
    tile_size: (usize, usize),
) -> Result<Vec<u8>, Error> {
    use turbojpeg::{Colorspace, Decompressor, Image, PixelFormat};

    let failed = |error: turbojpeg::Error| Error::Format(format!("jpeg block: {error}"));
    let mut decompressor = Decompressor::new().map_err(failed)?;
    let header = decompressor.read_header(&stream).map_err(failed)?;
    check_block_size("jpeg", (header.width, header.height), tile_size)?;
    let declared = matches!(
        (header.colorspace, encoded_colour),
        (Colorspace::Gray, JpegColour::Grey)
            | (Colorspace::RGB, JpegColour::Rgb)
            | (Colorspace::YCbCr, JpegColour::YCbCr)
    );
    if !declared {
        return Err(jpeg_colour_mismatch(header.colorspace, encoded_colour));
    }
    let format = if encoded_colour == JpegColour::Grey {
        PixelFormat::GRAY
    } else {
        PixelFormat::RGB
    };
    let pitch = header.width * format.size();
    let mut pixels = vec![0; pitch * header.height];
    // tj3Init zeroes TJPARAM_FASTUPSAMPLE and TJPARAM_FASTDCT, giving the fancy upsampling and accurate DCT libtiff decodes with
    let output = Image {
        pixels: pixels.as_mut_slice(),
        width: header.width,
        pitch,
        height: header.height,
        format,
    };
    decompressor.decompress(&stream, output).map_err(failed)?;
    Ok(pixels)
}

fn webp_pixels(
    block: Vec<u8>,
    samples: usize,
    tile_size: (usize, usize),
) -> Result<Vec<u8>, Error> {
    let failed = |error: image_webp::DecodingError| Error::Format(format!("webp block: {error}"));
    let mut decoder = image_webp::WebPDecoder::new(io::Cursor::new(block)).map_err(failed)?;
    let (columns, rows) = decoder.dimensions();
    check_block_size("webp", (columns as usize, rows as usize), tile_size)?;
    let bands = if decoder.has_alpha() { 4 } else { 3 };
    // libtiff reads a 3 band webp into a 4 band tiff, and libwebp writes one when alpha is fully opaque
    if bands != samples && (bands, samples) != (3, 4) {
        return Err(Error::Format(format!(
            "webp block has {bands} bands, and the tiff has {samples} samples per pixel"
        )));
    }
    let size = decoder
        .output_buffer_size()
        .ok_or_else(|| Error::Format("webp block is too large to decode".into()))?;
    let mut pixels = vec![0; size];
    decoder.read_image(&mut pixels).map_err(failed)?;
    if bands == samples {
        return Ok(pixels);
    }
    Ok(pixels
        .as_chunks::<3>()
        .0
        .iter()
        .flat_map(|rgb| [rgb[0], rgb[1], rgb[2], u8::MAX])
        .collect())
}

fn blank_masked_pixels<T: Copy>(
    l: &CogLevel,
    mask: &TransparencyMask,
    (stored, stored_rows): (Vec<u8>, usize),
    values: &mut [T],
    absent: T,
) -> Result<(), Error> {
    let row_bytes = packed_row_bytes(l.tile_width, mask.bits);
    let opacity = decompressed_tile(mask.compression, stored, row_bytes * stored_rows)?;
    for (pixel, pixel_samples) in values.chunks_exact_mut(l.samples).enumerate() {
        let (row, col) = (pixel / l.tile_width, pixel % l.tile_width);
        let row_start = row * row_bytes;
        // tiff fill order 1 packs the leftmost pixel into the high bit of each byte
        let opaque = if mask.bits == 1 {
            opacity[row_start + col / 8] & (0x80u8 >> (col % 8)) != 0
        } else {
            opacity[row_start + col] != 0
        };
        if !opaque {
            pixel_samples.fill(absent);
        }
    }
    Ok(())
}

fn pixel_interleaved<T: Copy>(mut planes: Vec<Vec<T>>) -> Vec<T> {
    if planes.len() == 1 {
        return planes.pop().expect("one plane");
    }
    let pixels = planes[0].len();
    let mut values = Vec::with_capacity(pixels * planes.len());
    for pixel in 0..pixels {
        values.extend(planes.iter().map(|plane| plane[pixel]));
    }
    values
}

// libtiff reads at most TIFF_MAX_DIR_COUNT directories
const MAX_IFDS: usize = 1_048_576;

struct IfdChain<'a, R: RangeRead> {
    source: &'a R,
    bigtiff: bool,
    byte_order: ByteOrder,
    next_ifd_offset: u64,
    visited: std::collections::HashSet<u64>,
}

impl<'a, R: RangeRead> IfdChain<'a, R> {
    fn open(source: &'a R) -> Result<Self, Error> {
        let header = source.read_range(0, 8)?;
        let byte_order = ByteOrder::of_tiff(&header)?;
        let version = byte_order.unsigned(&header[2..4]);
        let offset_size = byte_order.unsigned(&header[4..6]);
        let pad = byte_order.unsigned(&header[6..8]);
        let (bigtiff, next_ifd_offset) = match (version, offset_size, pad) {
            (42, _, _) => (false, byte_order.unsigned(&header[4..8])),
            // bigtiff follows version 43 with offset size 8, a zero pad and an 8 byte first ifd offset
            (43, 8, 0) => (true, byte_order.unsigned(&source.read_range(8, 8)?)),
            _ => {
                return Err(Error::Format(format!(
                    "tiff version {version} with offset size {offset_size}, and geotiff-reader \
                     reads classic tiff (42) and BigTIFF (43) with 8 byte offsets"
                )));
            }
        };
        Ok(IfdChain {
            source,
            bigtiff,
            byte_order,
            next_ifd_offset,
            visited: std::collections::HashSet::new(),
        })
    }
}

impl<R: RangeRead> Iterator for IfdChain<'_, R> {
    type Item = Result<Ifd, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.next_ifd_offset == 0 {
            return None;
        }
        let at = std::mem::take(&mut self.next_ifd_offset);
        if !self.visited.insert(at) {
            return Some(Err(Error::Format(format!(
                "ifd chain returns to the ifd at byte {at}"
            ))));
        }
        if self.visited.len() > MAX_IFDS {
            return Some(Err(Error::Format(format!(
                "tiff chains more than {MAX_IFDS} ifds, the most libtiff reads"
            ))));
        }
        let (ifd, following) = match Ifd::read(self.source, at, self.bigtiff, self.byte_order) {
            Ok(read) => read,
            Err(err) => return Some(Err(err)),
        };
        self.next_ifd_offset = following;
        Some(Ok(ifd))
    }
}

impl<R: RangeRead> CogReader<R> {
    pub fn open(source: R) -> Result<Self, Error> {
        let mut levels = Vec::new();
        let mut masks = Vec::new();
        let mut full_resolution: Option<FullResolution> = None;
        for ifd in IfdChain::open(&source)? {
            let ifd = ifd?;
            let new_subfile_type = ifd.integer(254, 0)?;
            // tiff NewSubfileType bit 2 marks transparency masks
            if new_subfile_type & 4 != 0 {
                masks.push(parse_mask_ifd(&source, &ifd)?);
                continue;
            }
            match &full_resolution {
                None => {
                    let parsed = parse_full_resolution_ifd(&source, &ifd)?;
                    levels.push(parsed.level.clone());
                    full_resolution = Some(parsed);
                }
                // tiff NewSubfileType bit 0 marks overviews, and gdal reads other ifds as subdatasets
                Some(full) if new_subfile_type & 1 != 0 => {
                    levels.push(parse_overview_ifd(&source, &ifd, &full.level)?)
                }
                Some(_) => {}
            }
        }
        let Some(full) = full_resolution else {
            return Err(Error::Format("tiff has no ifd".into()));
        };
        attach_masks(&mut levels, masks)?;
        Ok(CogReader {
            files: vec![source],
            levels,
            georeferencing: full.georeferencing,
            geo_keys: full.geo_keys,
            rpc_coefficient_values: full.rpc_coefficient_values,
        })
    }

    pub fn levels(&self) -> &[CogLevel] {
        &self.levels
    }

    pub fn meta(&self) -> Result<&GeoTiffMetadata, Error> {
        let reason = match &self.georeferencing {
            Georeferencing::Grid(meta) => return Ok(meta),
            Georeferencing::Rotated(_) => {
                "has a rotated or east-west flipped ModelTransformation".to_string()
            }
            Georeferencing::Tiepoints(tiepoints) => format!(
                "is georeferenced by {} ground control points and no geotransform",
                tiepoints.len()
            ),
            Georeferencing::Rpc => "is georeferenced by RPCs and no geotransform".to_string(),
            Georeferencing::Missing => "has no georeferencing".to_string(),
        };
        Err(Error::Unsupported(format!(
            "the tiff {reason}, and a pixel grid needs a ModelPixelScale with a ModelTiepoint, or \
             a ModelTransformation without rotation"
        )))
    }

    pub fn with_geotransform(mut self, geotransform: [f64; 6]) -> Self {
        let (full_width, full_height) = (self.levels[0].width, self.levels[0].height);
        let georeferencing = geotransform_georeferencing(geotransform, full_height, &self.geo_keys);
        let (pixel_width, pixel_height) = full_resolution_pixel_size(&georeferencing);
        // gdal geotransform element 5 is the row step, positive when rows run south
        let south_up = matches!(georeferencing, Georeferencing::Grid(_)) && geotransform[5] > 0.0;
        for (index, level) in self.levels.iter_mut().enumerate() {
            (level.pixel_width, level.pixel_height) = match index {
                0 => (pixel_width, pixel_height),
                // gdal sizes overview pixels by the ratio of the level sizes
                _ => (
                    pixel_width * full_width as f64 / level.width as f64,
                    pixel_height * full_height as f64 / level.height as f64,
                ),
            };
            level.south_up = south_up;
        }
        self.georeferencing = georeferencing;
        self
    }

    pub fn with_overview_file(mut self, overviews: R) -> Result<Self, Error> {
        // gdal reads an .ovr only for a tiff without internal overviews
        if self.levels.len() > 1 {
            return Err(Error::InvalidInput(format!(
                "the tiff has {} internal overviews, and gdal reads an .ovr only without them",
                self.levels.len() - 1
            )));
        }
        let file = self.files.len();
        let mut levels = Vec::new();
        let mut masks = Vec::new();
        for ifd in IfdChain::open(&overviews)? {
            let ifd = ifd?;
            // tiff NewSubfileType bit 2 marks transparency masks
            if ifd.integer(254, 0)? & 4 != 0 {
                masks.push(parse_mask_ifd(&overviews, &ifd)?);
                continue;
            }
            let mut level = parse_overview_ifd(&overviews, &ifd, &self.levels[0])?;
            level.file = file;
            levels.push(level);
        }
        attach_masks(&mut levels, masks)?;
        self.levels.extend(levels);
        self.files.push(overviews);
        Ok(self)
    }

    pub fn with_mask_file(mut self, masks: R) -> Result<Self, Error> {
        // gdal reads a .msk only for a tiff without an internal mask
        if self.levels.iter().any(|level| level.mask.is_some()) {
            return Err(Error::InvalidInput(
                "the tiff has an internal mask, and gdal reads a .msk only without one".into(),
            ));
        }
        let file = self.files.len();
        let mut mask_levels = Vec::new();
        for ifd in IfdChain::open(&masks)? {
            let mut mask = parse_layout(&masks, &ifd?, (1.0, 1.0))?;
            mask.file = file;
            mask_levels.push(mask);
        }
        if mask_levels.len() != self.levels.len() {
            return Err(Error::Format(format!(
                "the .msk has {} ifds for {} levels, and CogReader applies masks only when \
                 every level has one",
                mask_levels.len(),
                self.levels.len()
            )));
        }
        for (level, mut mask) in self.levels.iter_mut().zip(mask_levels) {
            // gdal CreateMaskBand writes a .msk of one byte or bit sample per pixel
            let one_mask_sample = mask.samples == 1 && mask.sample_format() == SampleFormat::U8;
            if !one_mask_sample || (mask.width, mask.height) != (level.width, level.height) {
                return Err(Error::Format(format!(
                    "the .msk ifd of {}x{} pixels with {} {} samples does not mask the {}x{} \
                     level, and CogReader reads one u8 sample per pixel",
                    mask.width,
                    mask.height,
                    mask.samples,
                    mask.sample_format().name(),
                    level.width,
                    level.height
                )));
            }
            // gdal reads .msk rows in the order of the tiff's rows
            mask.south_up = level.south_up;
            level.mask = Some(LevelMask::External(Box::new(mask)));
        }
        self.files.push(masks);
        Ok(self)
    }

    pub fn georeferencing(&self) -> &Georeferencing {
        &self.georeferencing
    }

    pub fn rpc_coefficients(&self) -> Result<Option<RpcCoefficients>, Error> {
        let Some(values) = &self.rpc_coefficient_values else {
            return Ok(None);
        };
        let values: &[f64; 92] = values.as_slice().try_into().map_err(|_| {
            Error::Unsupported(format!(
                "RPCCoefficientTag holds {} values, and geotiff defines 92",
                values.len()
            ))
        })?;
        let twenty = |first: usize| -> [f64; 20] {
            values[first..first + 20].try_into().expect("twenty values")
        };
        // gdal's TIFFRPCTagToRPCMetadata reads the tag in this order
        Ok(Some(RpcCoefficients {
            error_bias: values[0],
            error_random: values[1],
            line_offset: values[2],
            sample_offset: values[3],
            latitude_offset: values[4],
            longitude_offset: values[5],
            height_offset: values[6],
            line_scale: values[7],
            sample_scale: values[8],
            latitude_scale: values[9],
            longitude_scale: values[10],
            height_scale: values[11],
            line_numerator: twenty(12),
            line_denominator: twenty(32),
            sample_numerator: twenty(52),
            sample_denominator: twenty(72),
        }))
    }

    pub fn geo_keys(&self) -> &GeoKeyDirectory {
        &self.geo_keys
    }

    pub fn select_level(&self, target_pixel_width: f64) -> usize {
        let mut best = 0;
        for (i, level) in self.levels.iter().enumerate() {
            if level.pixel_width <= target_pixel_width * (1.0 + 1e-9)
                && level.pixel_width > self.levels[best].pixel_width
            {
                best = i;
            }
        }
        best
    }

    pub fn read_window(
        &self,
        level: usize,
        col0: usize,
        row0: usize,
        cols: usize,
        rows: usize,
    ) -> Result<Vec<f64>, Error> {
        let samples = self.level_at(level)?.samples;
        if samples != 1 {
            return Err(Error::Format(format!(
                "{samples} samples per pixel, read multi-band cogs with read_window_bands"
            )));
        }
        let mut bands = self.read_window_bands(level, col0, row0, cols, rows)?;
        Ok(bands.remove(0))
    }

    pub fn read_window_bands(
        &self,
        level: usize,
        col0: usize,
        row0: usize,
        cols: usize,
        rows: usize,
    ) -> Result<Vec<Vec<f64>>, Error> {
        let window = PixelWindow {
            col0,
            row0,
            cols,
            rows,
        };
        read_bands(&self.files, self.level_at(level)?, window)
    }

    pub fn read_window_typed(
        &self,
        level: usize,
        col0: usize,
        row0: usize,
        cols: usize,
        rows: usize,
    ) -> Result<Vec<TypedSamples>, Error> {
        let window = PixelWindow {
            col0,
            row0,
            cols,
            rows,
        };
        read_typed(&self.files, self.level_at(level)?, window)
    }

    pub fn read_window_masked(
        &self,
        level: usize,
        col0: usize,
        row0: usize,
        cols: usize,
        rows: usize,
    ) -> Result<MaskedSamples, Error> {
        let window = PixelWindow {
            col0,
            row0,
            cols,
            rows,
        };
        read_masked(&self.files, self.level_at(level)?, window)
    }

    fn level_at(&self, level: usize) -> Result<&CogLevel, Error> {
        self.levels
            .get(level)
            .ok_or_else(|| Error::Format(format!("no overview level {level}")))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TypedSamples {
    U8 {
        values: Vec<u8>,
        nodata: Option<u8>,
    },
    I8 {
        values: Vec<i8>,
        nodata: Option<i8>,
    },
    U16 {
        values: Vec<u16>,
        nodata: Option<u16>,
    },
    I16 {
        values: Vec<i16>,
        nodata: Option<i16>,
    },
    U32 {
        values: Vec<u32>,
        nodata: Option<u32>,
    },
    I32 {
        values: Vec<i32>,
        nodata: Option<i32>,
    },
    F32(Vec<f32>),
    F64(Vec<f64>),
    I64 {
        values: Vec<i64>,
        nodata: Option<i64>,
    },
    U64 {
        values: Vec<u64>,
        nodata: Option<u64>,
    },
    CI16 {
        values: Vec<Complex<i16>>,
        nodata: Option<f64>,
    },
    CI32 {
        values: Vec<Complex<i32>>,
        nodata: Option<f64>,
    },
    CF32 {
        values: Vec<Complex<f32>>,
        nodata: Option<f64>,
    },
    CF64 {
        values: Vec<Complex<f64>>,
        nodata: Option<f64>,
    },
}

fn no_f64_read(format: SampleFormat) -> Error {
    Error::Unsupported(format!(
        "{} samples do not fit an f64, read them typed",
        format.name()
    ))
}

fn widened_values<T: F64Sample>(values: &[T]) -> Vec<f64> {
    values.iter().map(|&value| value.to_f64()).collect()
}

impl TypedSamples {
    pub fn format(&self) -> SampleFormat {
        match self {
            TypedSamples::U8 { .. } => SampleFormat::U8,
            TypedSamples::I8 { .. } => SampleFormat::I8,
            TypedSamples::U16 { .. } => SampleFormat::U16,
            TypedSamples::I16 { .. } => SampleFormat::I16,
            TypedSamples::U32 { .. } => SampleFormat::U32,
            TypedSamples::I32 { .. } => SampleFormat::I32,
            TypedSamples::F32(_) => SampleFormat::F32,
            TypedSamples::F64(_) => SampleFormat::F64,
            TypedSamples::I64 { .. } => SampleFormat::I64,
            TypedSamples::U64 { .. } => SampleFormat::U64,
            TypedSamples::CI16 { .. } => SampleFormat::CI16,
            TypedSamples::CI32 { .. } => SampleFormat::CI32,
            TypedSamples::CF32 { .. } => SampleFormat::CF32,
            TypedSamples::CF64 { .. } => SampleFormat::CF64,
        }
    }

    pub fn widened(&self) -> Result<Vec<f64>, Error> {
        Ok(match self {
            TypedSamples::U8 { values, .. } => widened_values(values),
            TypedSamples::I8 { values, .. } => widened_values(values),
            TypedSamples::U16 { values, .. } => widened_values(values),
            TypedSamples::I16 { values, .. } => widened_values(values),
            TypedSamples::U32 { values, .. } => widened_values(values),
            TypedSamples::I32 { values, .. } => widened_values(values),
            TypedSamples::F32(values) => widened_values(values),
            TypedSamples::F64(values) => values.clone(),
            TypedSamples::I64 { .. }
            | TypedSamples::U64 { .. }
            | TypedSamples::CI16 { .. }
            | TypedSamples::CI32 { .. }
            | TypedSamples::CF32 { .. }
            | TypedSamples::CF64 { .. } => return Err(no_f64_read(self.format())),
        })
    }
}

fn read_bands<R: RangeRead>(
    files: &[R],
    l: &CogLevel,
    window: PixelWindow,
) -> Result<Vec<Vec<f64>>, Error> {
    if !l.sample_format().fits_f64() {
        return Err(no_f64_read(l.sample_format()));
    }
    let fill = PlaneFill {
        absent: f64::NAN,
        // gdal NullBlock fills image tiles with no bytes with nodata, or zero without one
        empty_tile: if l.nodata.is_some() { f64::NAN } else { 0.0 },
    };
    read_planes(files, l, window, fill, |bytes, rows| {
        decode_tile(l, bytes, rows)
    })
}

fn read_typed<R: RangeRead>(
    files: &[R],
    l: &CogLevel,
    window: PixelWindow,
) -> Result<Vec<TypedSamples>, Error> {
    match l.sample_format() {
        SampleFormat::U8 => read_stored_bands(files, l, window, |values, nodata| {
            TypedSamples::U8 { values, nodata }
        }),
        SampleFormat::I8 => read_stored_bands(files, l, window, |values, nodata| {
            TypedSamples::I8 { values, nodata }
        }),
        SampleFormat::U16 => read_stored_bands(files, l, window, |values, nodata| {
            TypedSamples::U16 { values, nodata }
        }),
        SampleFormat::I16 => read_stored_bands(files, l, window, |values, nodata| {
            TypedSamples::I16 { values, nodata }
        }),
        SampleFormat::U32 => read_stored_bands(files, l, window, |values, nodata| {
            TypedSamples::U32 { values, nodata }
        }),
        SampleFormat::I32 => read_stored_bands(files, l, window, |values, nodata| {
            TypedSamples::I32 { values, nodata }
        }),
        SampleFormat::F32 => {
            read_stored_bands(files, l, window, |values, _| TypedSamples::F32(values))
        }
        SampleFormat::F64 => {
            read_stored_bands(files, l, window, |values, _| TypedSamples::F64(values))
        }
        SampleFormat::I64 => read_stored_bands(files, l, window, |values, nodata| {
            TypedSamples::I64 { values, nodata }
        }),
        SampleFormat::U64 => read_stored_bands(files, l, window, |values, nodata| {
            TypedSamples::U64 { values, nodata }
        }),
        SampleFormat::CI16 => read_stored_bands(files, l, window, |values, nodata| {
            TypedSamples::CI16 { values, nodata }
        }),
        SampleFormat::CI32 => read_stored_bands(files, l, window, |values, nodata| {
            TypedSamples::CI32 { values, nodata }
        }),
        SampleFormat::CF32 => read_stored_bands(files, l, window, |values, nodata| {
            TypedSamples::CF32 { values, nodata }
        }),
        SampleFormat::CF64 => read_stored_bands(files, l, window, |values, nodata| {
            TypedSamples::CF64 { values, nodata }
        }),
    }
}

pub struct MaskedSamples {
    pub bands: Vec<TypedSamples>,
    pub valid: Vec<bool>,
}

fn read_masked<R: RangeRead>(
    files: &[R],
    l: &CogLevel,
    window: PixelWindow,
) -> Result<MaskedSamples, Error> {
    if l.mask.is_none() {
        return Err(Error::Format(
            "this level has no transparency mask to read".into(),
        ));
    }
    match l.sample_format() {
        SampleFormat::U8 => read_stored_masked(files, l, window, |values, nodata| {
            TypedSamples::U8 { values, nodata }
        }),
        SampleFormat::I8 => read_stored_masked(files, l, window, |values, nodata| {
            TypedSamples::I8 { values, nodata }
        }),
        SampleFormat::U16 => read_stored_masked(files, l, window, |values, nodata| {
            TypedSamples::U16 { values, nodata }
        }),
        SampleFormat::I16 => read_stored_masked(files, l, window, |values, nodata| {
            TypedSamples::I16 { values, nodata }
        }),
        SampleFormat::U32 => read_stored_masked(files, l, window, |values, nodata| {
            TypedSamples::U32 { values, nodata }
        }),
        SampleFormat::I32 => read_stored_masked(files, l, window, |values, nodata| {
            TypedSamples::I32 { values, nodata }
        }),
        SampleFormat::F32 => {
            read_stored_masked(files, l, window, |values, _| TypedSamples::F32(values))
        }
        SampleFormat::F64 => {
            read_stored_masked(files, l, window, |values, _| TypedSamples::F64(values))
        }
        SampleFormat::I64 => read_stored_masked(files, l, window, |values, nodata| {
            TypedSamples::I64 { values, nodata }
        }),
        SampleFormat::U64 => read_stored_masked(files, l, window, |values, nodata| {
            TypedSamples::U64 { values, nodata }
        }),
        SampleFormat::CI16 => read_stored_masked(files, l, window, |values, nodata| {
            TypedSamples::CI16 { values, nodata }
        }),
        SampleFormat::CI32 => read_stored_masked(files, l, window, |values, nodata| {
            TypedSamples::CI32 { values, nodata }
        }),
        SampleFormat::CF32 => read_stored_masked(files, l, window, |values, nodata| {
            TypedSamples::CF32 { values, nodata }
        }),
        SampleFormat::CF64 => read_stored_masked(files, l, window, |values, nodata| {
            TypedSamples::CF64 { values, nodata }
        }),
    }
}

fn read_stored_masked<R: RangeRead, T: Sample>(
    files: &[R],
    l: &CogLevel,
    window: PixelWindow,
    band: impl Fn(Vec<T>, Option<T::Nodata>) -> TypedSamples,
) -> Result<MaskedSamples, Error> {
    let nodata = sample_nodata::<T>(l.nodata)?;
    let fill = PlaneFill {
        absent: None,
        // gdal NullBlock fills image tiles with no bytes with nodata, or zero without one
        empty_tile: Some(nodata.map_or(T::ZERO, T::of_nodata)),
    };
    let planes = read_planes(files, l, window, fill, |bytes, rows| {
        Ok(native_samples::<T>(&unpacked_tile(l, bytes, rows)?)
            .into_iter()
            .map(Some)
            .collect())
    })?;
    let valid = planes[0].iter().map(Option::is_some).collect();
    let absent = nodata.map_or(T::ABSENT_WITHOUT_NODATA, T::of_nodata);
    let bands = planes
        .into_iter()
        .map(|plane| {
            let values = plane.into_iter().map(|value| value.unwrap_or(absent));
            band(values.collect(), nodata)
        })
        .collect();
    Ok(MaskedSamples { bands, valid })
}

fn read_stored_bands<R: RangeRead, T: Sample>(
    files: &[R],
    l: &CogLevel,
    window: PixelWindow,
    band: impl Fn(Vec<T>, Option<T::Nodata>) -> TypedSamples,
) -> Result<Vec<TypedSamples>, Error> {
    let nodata = sample_nodata::<T>(l.nodata)?;
    if !T::FORMAT.is_float() && l.mask.is_some() && nodata.is_none() {
        return Err(Error::Format(format!(
            "this {} level has a transparency mask and no GDAL_NODATA, so a typed read \
             has no value to give masked pixels",
            T::FORMAT.name()
        )));
    }
    let absent = nodata.map_or(T::ABSENT_WITHOUT_NODATA, T::of_nodata);
    let fill = PlaneFill {
        absent,
        // gdal NullBlock fills tiles with no bytes with nodata, or zero without one
        empty_tile: nodata.map_or(T::ZERO, T::of_nodata),
    };
    let planes = read_planes(files, l, window, fill, |bytes, rows| {
        Ok(native_samples::<T>(&unpacked_tile(l, bytes, rows)?))
    })?;
    Ok(planes
        .into_iter()
        .map(|plane| band(plane, nodata))
        .collect())
}

fn read_planes<R: RangeRead, T: Copy>(
    files: &[R],
    l: &CogLevel,
    window: PixelWindow,
    fill: PlaneFill<T>,
    decode: impl Fn(Vec<u8>, usize) -> Result<Vec<T>, Error>,
) -> Result<Vec<Vec<T>>, Error> {
    let absent = fill.absent;
    let mut planes = read_north_up_planes(files, l, window, fill, decode)?;
    let Some(LevelMask::External(mask)) = &l.mask else {
        return Ok(planes);
    };
    let opaque_fill = PlaneFill {
        absent: 0u8,
        // gdal reads mask blocks with no bytes as all zero
        empty_tile: 0,
    };
    let opacity = read_north_up_planes(files, mask, window, opaque_fill, |bytes, rows| {
        unpacked_tile(mask, bytes, rows)
    })?;
    for (pixel, _) in opacity[0]
        .iter()
        .enumerate()
        .filter(|(_, opacity)| **opacity == 0)
    {
        for plane in &mut planes {
            plane[pixel] = absent;
        }
    }
    Ok(planes)
}

fn read_north_up_planes<R: RangeRead, T: Copy>(
    files: &[R],
    l: &CogLevel,
    window: PixelWindow,
    fill: PlaneFill<T>,
    decode: impl Fn(Vec<u8>, usize) -> Result<Vec<T>, Error>,
) -> Result<Vec<Vec<T>>, Error> {
    if !l.south_up {
        return read_stored_planes(files, l, window, fill, decode);
    }
    let PixelWindow {
        col0,
        row0,
        cols,
        rows,
    } = window;
    let mut out = vec![vec![fill.absent; cols * rows]; l.samples];
    // window row r is stored row height - 1 - row0 - r in a south-up file
    let stored_start = l.height.saturating_sub(row0 + rows);
    let stored_end = l.height.saturating_sub(row0);
    if stored_start >= stored_end {
        return Ok(out);
    }
    let stored_window = PixelWindow {
        col0,
        row0: stored_start,
        cols,
        rows: stored_end - stored_start,
    };
    let stored = read_stored_planes(files, l, stored_window, fill, decode)?;
    for (plane, stored_plane) in out.iter_mut().zip(stored) {
        for (index, stored_row) in stored_plane.chunks_exact(cols).enumerate() {
            let row = l.height - 1 - row0 - (stored_start + index);
            plane[row * cols..(row + 1) * cols].copy_from_slice(stored_row);
        }
    }
    Ok(out)
}

fn read_stored_planes<R: RangeRead, T: Copy>(
    files: &[R],
    l: &CogLevel,
    window: PixelWindow,
    fill: PlaneFill<T>,
    decode: impl Fn(Vec<u8>, usize) -> Result<Vec<T>, Error>,
) -> Result<Vec<Vec<T>>, Error> {
    let PixelWindow {
        col0,
        row0,
        cols,
        rows,
    } = window;
    let mut out = vec![vec![fill.absent; cols * rows]; l.samples];
    if col0 < l.width && row0 < l.height && cols > 0 && rows > 0 {
        let last_col = (col0 + cols - 1).min(l.width - 1);
        let last_row = (row0 + rows - 1).min(l.height - 1);
        let blocks_per_plane = l.tiles_across() * l.height.div_ceil(l.tile_height);
        let mut tiles = Vec::new();
        let mut ranges = Vec::new();
        let mut mask_ranges = Vec::new();
        for tr in row0 / l.tile_height..=last_row / l.tile_height {
            for tc in col0 / l.tile_width..=last_col / l.tile_width {
                let idx = tr * l.tiles_across() + tc;
                if let Some(LevelMask::Internal(mask)) = &l.mask {
                    // gdal reads mask tiles with no bytes as all zero
                    if mask.tile_byte_counts[idx] == 0 {
                        continue;
                    }
                    mask_ranges.push((mask.tile_offsets[idx], mask.tile_byte_counts[idx]));
                }
                tiles.push((tc, tr));
                for plane in 0..l.block_planes() {
                    let block = plane * blocks_per_plane + idx;
                    if l.tile_byte_counts[block] != 0 {
                        ranges.push((l.tile_offsets[block], l.tile_byte_counts[block]));
                    }
                }
            }
        }
        let stored_image_count = ranges.len();
        ranges.extend(mask_ranges);
        // one call for every touched tile, so a multiplexing
        // transport fetches them concurrently
        let mut fetched = files[l.file].read_ranges(&ranges)?;
        let mut stored_masks = fetched.split_off(stored_image_count).into_iter();
        let mut stored_images = fetched.into_iter();
        for (tc, tr) in tiles {
            let idx = tr * l.tiles_across() + tc;
            let stored_rows = l.stored_rows(tr);
            let mut planes = Vec::with_capacity(l.block_planes());
            for plane in 0..l.block_planes() {
                let values = if l.tile_byte_counts[plane * blocks_per_plane + idx] == 0 {
                    vec![fill.empty_tile; l.tile_width * stored_rows * l.block_samples()]
                } else {
                    let bytes = stored_images
                        .next()
                        .expect("read_ranges returns one result per range");
                    decode(bytes, stored_rows)?
                };
                planes.push(values);
            }
            let mut values = pixel_interleaved(planes);
            if let (Some(LevelMask::Internal(mask)), Some(stored)) = (&l.mask, stored_masks.next())
            {
                blank_masked_pixels(l, mask, (stored, stored_rows), &mut values, fill.absent)?;
            }
            for (band, plane) in out.iter_mut().enumerate() {
                copy_tile(&values, l, band, (tc, tr), window, plane);
            }
        }
    }
    Ok(out)
}

fn unpacked_tile(l: &CogLevel, bytes: Vec<u8>, rows: usize) -> Result<Vec<u8>, Error> {
    let samples = l.block_samples();
    let expected = l.block_row_bytes() * rows;
    let tile_size = (l.tile_width, rows);
    if let Some(lerc) = l.lerc {
        return checked_length(lerc_samples(l, lerc, bytes, rows)?, expected);
    }
    let mut raw = match (&l.jpeg, &l.fax) {
        (Some(jpeg), _) => checked_length(jpeg_pixels(jpeg, bytes, tile_size)?, expected)?,
        (None, Some(fax)) => checked_length(fax_rows(fax, &bytes, rows)?, expected)?,
        // libtiff COMPRESSION_WEBP
        (None, None) if l.compression == 50001 => {
            checked_length(webp_pixels(bytes, samples, tile_size)?, expected)?
        }
        (None, None) => decompressed_tile(l.compression, bytes, expected)?,
    };
    if !l.bits.is_multiple_of(8) {
        return Ok(unpacked_bits(
            &raw,
            l.tile_width * samples,
            l.bits,
            l.sample_format(),
        ));
    }
    let sample = (l.bits / 8) as usize;
    // libtiff swaps samples before horizontal accumulation, and fpAcc byte planes run most significant first in either byte order
    if l.predictor != 3 {
        // libtiff horAcc swaps a complex sample whole, and gdal swaps its two parts when there is no predictor
        let swapped_bytes = match l.sample_format().is_complex() && l.predictor == 1 {
            true => sample / 2,
            false => sample,
        };
        l.byte_order.swap_to_little_endian(&mut raw, swapped_bytes);
    }
    match l.predictor {
        1 => {}
        2 => undo_horizontal(&mut raw, l.tile_width * samples, samples, l.bits),
        3 => raw = undo_fp(&raw, l.tile_width * samples, samples, sample),
        other => return Err(Error::Format(format!("predictor {other} unsupported"))),
    }
    if (l.format, l.bits) == (3, 16) {
        return Ok(raw
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|half| f32_of_half(u16::from_le_bytes([half[0], half[1]])).to_le_bytes())
            .collect());
    }
    Ok(raw)
}

fn unpacked_bits(raw: &[u8], row_samples: usize, bits: u32, format: SampleFormat) -> Vec<u8> {
    let bits = bits as usize;
    let mut out = Vec::with_capacity(raw.len() * 8 / bits * format.bytes() as usize);
    // gdal packs NBITS samples most significant bit first, each row starting on a new byte
    for row in raw.chunks_exact(packed_row_bytes(row_samples, bits as u32)) {
        for first_bit in (0..row_samples).map(|index| index * bits) {
            let value = (first_bit..first_bit + bits).fold(0u32, |value, bit| {
                (value << 1) | u32::from(row[bit / 8] >> (7 - bit % 8) & 1)
            });
            match format {
                SampleFormat::U8 => out.push(value as u8),
                SampleFormat::U16 => out.extend_from_slice(&(value as u16).to_le_bytes()),
                SampleFormat::U32 => out.extend_from_slice(&value.to_le_bytes()),
                other => unreachable!(
                    "read_format widens packed samples to u8, u16 or u32, not {other:?}"
                ),
            }
        }
    }
    out
}

fn f32_of_half(half: u16) -> f32 {
    // ieee 754 binary16: a sign bit, 5 exponent bits biased by 15 and 10 fraction bits
    let sign = if half & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = i32::from((half >> 10) & 0x1f);
    let fraction = f32::from(half & 0x3ff);
    sign * match exponent {
        0 => fraction * 2f32.powi(-24),
        0x1f if fraction == 0.0 => f32::INFINITY,
        0x1f => f32::NAN,
        _ => (1.0 + fraction / 1024.0) * 2f32.powi(exponent - 15),
    }
}

fn decode_tile(l: &CogLevel, bytes: Vec<u8>, rows: usize) -> Result<Vec<f64>, Error> {
    let mut values = widen(&unpacked_tile(l, bytes, rows)?, l.sample_format())?;
    if let Some(nodata) = l.nodata.and_then(Nodata::f64) {
        for value in values.iter_mut().filter(|value| **value == nodata) {
            *value = f64::NAN;
        }
    }
    Ok(values)
}

fn undo_horizontal(raw: &mut [u8], count: usize, spp: usize, bits: u32) {
    let sample = (bits / 8) as usize;
    for row in raw.chunks_exact_mut(count * sample) {
        match bits {
            8 => {
                for i in spp..count {
                    row[i] = row[i].wrapping_add(row[i - spp]);
                }
            }
            16 => {
                for i in spp..count {
                    let p = (i - spp) * 2;
                    let prev = u16::from_le_bytes(row[p..p + 2].try_into().unwrap());
                    let cur = u16::from_le_bytes(row[i * 2..i * 2 + 2].try_into().unwrap());
                    row[i * 2..i * 2 + 2].copy_from_slice(&prev.wrapping_add(cur).to_le_bytes());
                }
            }
            // libtiff horAcc32 and horAcc64 add float samples as unsigned integers of their width
            32 => {
                for i in spp..count {
                    let p = (i - spp) * 4;
                    let prev = u32::from_le_bytes(row[p..p + 4].try_into().unwrap());
                    let cur = u32::from_le_bytes(row[i * 4..i * 4 + 4].try_into().unwrap());
                    row[i * 4..i * 4 + 4].copy_from_slice(&prev.wrapping_add(cur).to_le_bytes());
                }
            }
            64 => {
                for i in spp..count {
                    let p = (i - spp) * 8;
                    let prev = u64::from_le_bytes(row[p..p + 8].try_into().unwrap());
                    let cur = u64::from_le_bytes(row[i * 8..i * 8 + 8].try_into().unwrap());
                    row[i * 8..i * 8 + 8].copy_from_slice(&prev.wrapping_add(cur).to_le_bytes());
                }
            }
            other => unreachable!("parse_layout accepts 8, 16, 32 and 64 bit samples, not {other}"),
        }
    }
}

fn undo_fp(raw: &[u8], count: usize, spp: usize, sample: usize) -> Vec<u8> {
    let mut out = vec![0u8; raw.len()];
    let stride = count * sample;
    for (r, row) in raw.chunks_exact(stride).enumerate() {
        let mut planes = row.to_vec();
        // libtiff fpAcc adds each byte to the byte one pixel back, spp bytes earlier
        for i in spp..stride {
            planes[i] = planes[i].wrapping_add(planes[i - spp]);
        }
        for i in 0..count {
            for k in 0..sample {
                // byte k of the big-endian value sits in plane k
                out[r * stride + i * sample + (sample - 1 - k)] = planes[k * count + i];
            }
        }
    }
    out
}

fn native_samples<T: Sample>(raw: &[u8]) -> Vec<T> {
    raw.chunks_exact(size_of::<T>())
        .map(T::from_le_slice)
        .collect()
}

fn widened_samples<T: F64Sample>(raw: &[u8]) -> Vec<f64> {
    raw.chunks_exact(size_of::<T>())
        .map(|bytes| T::from_le_slice(bytes).to_f64())
        .collect()
}

fn widen(raw: &[u8], format: SampleFormat) -> Result<Vec<f64>, Error> {
    Ok(match format {
        SampleFormat::U8 => widened_samples::<u8>(raw),
        SampleFormat::I8 => widened_samples::<i8>(raw),
        SampleFormat::U16 => widened_samples::<u16>(raw),
        SampleFormat::I16 => widened_samples::<i16>(raw),
        SampleFormat::U32 => widened_samples::<u32>(raw),
        SampleFormat::I32 => widened_samples::<i32>(raw),
        SampleFormat::F32 => widened_samples::<f32>(raw),
        SampleFormat::F64 => widened_samples::<f64>(raw),
        SampleFormat::I64
        | SampleFormat::U64
        | SampleFormat::CI16
        | SampleFormat::CI32
        | SampleFormat::CF32
        | SampleFormat::CF64 => return Err(no_f64_read(format)),
    })
}

#[derive(Clone, Copy)]
struct PixelWindow {
    col0: usize,
    row0: usize,
    cols: usize,
    rows: usize,
}

struct PlaneFill<T> {
    absent: T,
    empty_tile: T,
}

fn copy_tile<T: Copy>(
    values: &[T],
    l: &CogLevel,
    band: usize,
    (tc, tr): (usize, usize),
    window: PixelWindow,
    out: &mut [T],
) {
    let PixelWindow {
        col0,
        row0,
        cols,
        rows,
    } = window;
    let tile_x = tc * l.tile_width;
    let tile_y = tr * l.tile_height;
    for ty in 0..l.tile_height {
        let img_y = tile_y + ty;
        if img_y < row0 || img_y > row0 + rows - 1 || img_y >= l.height {
            continue;
        }
        for tx in 0..l.tile_width {
            let img_x = tile_x + tx;
            if img_x < col0 || img_x > col0 + cols - 1 || img_x >= l.width {
                continue;
            }
            out[(img_y - row0) * cols + (img_x - col0)] =
                values[(ty * l.tile_width + tx) * l.samples + band];
        }
    }
}

fn color_map_entries(values: &[u64], bits: u32) -> Result<Vec<[u16; 3]>, Error> {
    // tiff 6.0 ColorMap holds 3 * 2^BitsPerSample shorts
    if bits > 16 || values.len() as u64 != 3u64 << bits {
        return Err(Error::Unsupported(format!(
            "ColorMap has {} values, and a {bits} bit palette needs three per sample value",
            values.len()
        )));
    }
    let shorts: Vec<u16> = values.iter().map(|&value| value as u16).collect();
    let entries = shorts.len() / 3;
    // tiff ColorMap lists every red, then every green, then every blue
    Ok((0..entries)
        .map(|index| {
            [
                shorts[index],
                shorts[entries + index],
                shorts[2 * entries + index],
            ]
        })
        .collect())
}

fn jpeg_blocks<R: RangeRead>(
    source: &R,
    ifd: &Ifd,
    samples: u64,
    band_interleaved: bool,
) -> Result<JpegBlocks, Error> {
    if ifd.entry(262).is_none() {
        return Err(Error::Unsupported(
            "jpeg ifd has no PhotometricInterpretation".into(),
        ));
    }
    let photometric = ifd.integer(262, 0)?;
    let encoded_colour = match (samples, photometric, band_interleaved) {
        // libtiff encodes each band of a band-interleaved file as a one-component jpeg
        (1, 0 | 1, _) | (_, 0..=2, true) => JpegColour::Grey,
        // zune-jpeg and libjpeg-turbo set the colour space from component ids, and libtiff writes 1, 2, 3 for YCbCr and R, G, B for RGB
        (3, 6, false) => JpegColour::YCbCr,
        (3, 2, false) => JpegColour::Rgb,
        _ => {
            return Err(Error::Unsupported(format!(
                "jpeg compression with {samples} samples per pixel, PhotometricInterpretation \
                 {photometric} and band interleaving {band_interleaved}, and CogReader reads \
                 jpeg greyscale, RGB or YCbCr with 3 pixel-interleaved samples, or \
                 band-interleaved planes that are not YCbCr"
            )));
        }
    };
    let Some(entry) = ifd.entry(347) else {
        return Ok(JpegBlocks {
            tables: Vec::new(),
            encoded_colour,
        });
    };
    let mut tables = ifd.bytes(source, entry)?;
    // jpeg SOI and EOI markers
    if !tables.starts_with(&[0xFF, 0xD8]) || !tables.ends_with(&[0xFF, 0xD9]) {
        return Err(Error::Unsupported(
            "JPEGTables does not run from an SOI to an EOI marker".into(),
        ));
    }
    tables.truncate(tables.len() - 2);
    Ok(JpegBlocks {
        tables,
        encoded_colour,
    })
}

fn read_geo_keys<R: RangeRead>(source: &R, ifd: &Ifd) -> Result<GeoKeyDirectory, Error> {
    let tag_bytes = |tag: u16| match ifd.entry(tag) {
        Some(entry) => ifd.bytes(source, entry),
        None => Ok(Vec::new()),
    };
    GeoKeyDirectory::read(
        ifd.byte_order,
        &tag_bytes(34735)?,
        &tag_bytes(34736)?,
        &tag_bytes(34737)?,
    )
}

#[derive(Debug, Clone)]
pub enum Georeferencing {
    Grid(GeoTiffMetadata),
    // gdal's geotransform order: origin x, pixel width, row rotation, origin y, column rotation, pixel height
    Rotated([f64; 6]),
    Tiepoints(Vec<[f64; 6]>),
    Rpc,
    Missing,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RpcCoefficients {
    pub error_bias: f64,
    pub error_random: f64,
    pub line_offset: f64,
    pub sample_offset: f64,
    pub latitude_offset: f64,
    pub longitude_offset: f64,
    pub height_offset: f64,
    pub line_scale: f64,
    pub sample_scale: f64,
    pub latitude_scale: f64,
    pub longitude_scale: f64,
    pub height_scale: f64,
    pub line_numerator: [f64; 20],
    pub line_denominator: [f64; 20],
    pub sample_numerator: [f64; 20],
    pub sample_denominator: [f64; 20],
}

struct FullResolution {
    level: CogLevel,
    georeferencing: Georeferencing,
    geo_keys: GeoKeyDirectory,
    rpc_coefficient_values: Option<Vec<f64>>,
}

const RPC_COEFFICIENT_TAG: u16 = 50844;

fn full_resolution_pixel_size(georeferencing: &Georeferencing) -> (f64, f64) {
    match georeferencing {
        Georeferencing::Grid(meta) => (meta.pixel_width, meta.pixel_height),
        // gdal gives a file without a geotransform pixels of one unit
        _ => (1.0, 1.0),
    }
}

fn parse_full_resolution_ifd<R: RangeRead>(source: &R, ifd: &Ifd) -> Result<FullResolution, Error> {
    let geo_keys = read_geo_keys(source, ifd)?;
    let height = ifd.integer(257, 0)? as usize;
    let tiepoints = doubles_tag(source, ifd, 33922)?.unwrap_or_default();
    // geotiff ModelTiepoint lists raster I, J, K and model X, Y, Z for each tiepoint
    if tiepoints.len() % 6 != 0 {
        return Err(Error::Unsupported(format!(
            "ModelTiepoint holds {} values, and geotiff stores six per tiepoint",
            tiepoints.len()
        )));
    }
    let transformation =
        fixed_doubles::<16>(doubles_tag(source, ifd, 34264)?, "ModelTransformation")?;
    let (georeferencing, south_up) = match (ifd.entry(33550), ifd.entry(33922), transformation) {
        (Some(scale), Some(tiepoint), _) => (
            Georeferencing::Grid(geo_metadata(
                ifd.byte_order,
                &ifd.bytes(source, scale)?,
                &ifd.bytes(source, tiepoint)?,
                geo_keys.clone(),
            )),
            false,
        ),
        (_, _, Some(matrix)) => {
            let georeferencing = transformation_georeferencing(matrix, height, &geo_keys);
            // geotiff ModelTransformation element 5 is the row step, positive when rows run south
            let south_up = matches!(georeferencing, Georeferencing::Grid(_)) && matrix[5] > 0.0;
            (georeferencing, south_up)
        }
        (_, Some(_), None) => (
            Georeferencing::Tiepoints(tiepoints.as_chunks::<6>().0.to_vec()),
            false,
        ),
        _ if ifd.entry(RPC_COEFFICIENT_TAG).is_some() => (Georeferencing::Rpc, false),
        _ => (Georeferencing::Missing, false),
    };
    let mut level = parse_layout(source, ifd, full_resolution_pixel_size(&georeferencing))?;
    level.south_up = south_up;
    Ok(FullResolution {
        level,
        georeferencing,
        geo_keys,
        rpc_coefficient_values: doubles_tag(source, ifd, RPC_COEFFICIENT_TAG)?,
    })
}

fn transformation_georeferencing(
    matrix: [f64; 16],
    height: usize,
    geo_keys: &GeoKeyDirectory,
) -> Georeferencing {
    // geotiff ModelTransformation maps raster I, J to model X = a I + b J + d and Y = e I + f J + h
    let mut geotransform = [
        matrix[3], matrix[0], matrix[1], matrix[7], matrix[4], matrix[5],
    ];
    let pixel_is_point = geo_keys.short(GT_RASTER_TYPE_KEY) == Some(RASTER_PIXEL_IS_POINT);
    if pixel_is_point {
        // gdal moves a RasterPixelIsPoint transformation half a pixel to the pixel corner
        geotransform[0] -= (geotransform[1] + geotransform[2]) / 2.0;
        geotransform[3] -= (geotransform[4] + geotransform[5]) / 2.0;
    }
    geotransform_georeferencing(geotransform, height, geo_keys)
}

fn geotransform_georeferencing(
    geotransform: [f64; 6],
    height: usize,
    geo_keys: &GeoKeyDirectory,
) -> Georeferencing {
    let [
        origin_x,
        pixel_width,
        row_rotation,
        origin_y,
        column_rotation,
        pixel_height,
    ] = geotransform;
    if row_rotation != 0.0 || column_rotation != 0.0 || pixel_width <= 0.0 || pixel_height == 0.0 {
        return Georeferencing::Rotated(geotransform);
    }
    // geotiff stores the southernmost row of a south-up file first
    let north_y = match pixel_height > 0.0 {
        true => origin_y + height as f64 * pixel_height,
        false => origin_y,
    };
    Georeferencing::Grid(GeoTiffMetadata {
        origin_x,
        origin_y: north_y,
        pixel_width,
        pixel_height: pixel_height.abs(),
        geo_keys: pixel_is_area_keys(geo_keys.clone()),
    })
}

fn parse_overview_ifd<R: RangeRead>(
    source: &R,
    ifd: &Ifd,
    full: &CogLevel,
) -> Result<CogLevel, Error> {
    let pixel_size = match ifd.entry(33550) {
        Some(scale) => {
            let scale = ifd.bytes(source, scale)?;
            let scale_along = |off: usize| ifd.byte_order.double(&scale[off..]);
            (scale_along(0), scale_along(8))
        }
        // gdal writes no ModelPixelScale on overview ifds
        None => {
            let width = ifd.integer(256, 0)? as f64;
            let height = ifd.integer(257, 0)? as f64;
            (
                full.pixel_width * full.width as f64 / width,
                full.pixel_height * full.height as f64 / height,
            )
        }
    };
    let mut level = parse_layout(source, ifd, pixel_size)?;
    level.south_up = full.south_up;
    Ok(level)
}

// libtiff _TIFFBuiltinCODECS lists these codecs, and geotiff-reader decodes none of them
const LIBTIFF_CODECS_GEOTIFF_READER_LACKS: [u64; 8] =
    [32766, 32771, 32809, 32909, 32946, 34661, 34676, 34677];

fn parse_layout<R: RangeRead>(
    source: &R,
    ifd: &Ifd,
    (pixel_width, pixel_height): (f64, f64),
) -> Result<CogLevel, Error> {
    let width = ifd.integer(256, 0)?;
    let height = ifd.integer(257, 0)?;
    // gdal rasters and grids.cpp nextGrid both stop at 2147483647 pixels a side
    let side = 1..=i32::MAX as u64;
    if !side.contains(&width) || !side.contains(&height) {
        return Err(Error::Format(format!(
            "ifd is {width} by {height} pixels, and geotiff-reader reads 1 to {} pixels a side",
            i32::MAX
        )));
    }
    let (width, height) = (width as usize, height as usize);
    let compression = ifd.integer(259, 1)?;
    let samples = ifd.integer(277, 1)?;
    // tiff RowsPerStrip defaults to 2^32 - 1, one strip for the whole image
    let rows_per_strip = ifd.integer(278, u64::from(u32::MAX))?;
    let planar = ifd.integer(284, 1)?;
    let predictor = ifd.integer(317, 1)?;
    let mut tile_w = ifd.integer(322, 0)? as usize;
    let mut tile_h = ifd.integer(323, 0)? as usize;

    let bits_list = ifd.integers(source, 258)?;
    let format_list = ifd.integers(source, 339)?;
    // tiff BitsPerSample defaults to 1 and SampleFormat to 1, unsigned integer
    let mut bits = 1u32;
    let mut format = 1u32;
    if let Some(&first) = bits_list.first() {
        if bits_list.iter().any(|&b| b != first) {
            return Err(Error::Format(
                "BitsPerSample differs across samples, every band must share one bit depth".into(),
            ));
        }
        bits = first as u32;
    }
    if let Some(&first) = format_list.first() {
        if format_list.iter().any(|&f| f != first) {
            return Err(Error::Format(
                "SampleFormat differs across samples, every band must share one sample format"
                    .into(),
            ));
        }
        format = first as u32;
    }

    let striped = tile_w == 0 && tile_h == 0;
    if striped {
        tile_w = width;
        tile_h = rows_per_strip.min(height as u64) as usize;
    }
    if tile_w == 0 || tile_h == 0 {
        return Err(Error::Format(format!(
            "ifd has TileWidth {tile_w}, TileLength {tile_h} and RowsPerStrip {rows_per_strip}, \
             and CogReader needs a tile or strip size above zero"
        )));
    }
    if !matches!(
        compression,
        1..=5 | 7 | 8 | 32773 | 34887 | 34925 | 50000 | 50001
    ) {
        let message = format!(
            "compression {compression} not supported, only uncompressed (1), ccitt (2, 3 and 4), \
             lzw (5), jpeg (7), deflate (8), packbits (32773), lerc (34887), lzma (34925), \
             zstd (50000) and webp (50001)"
        );
        // proj nextGrid refuses old-style jpeg (6) and codecs missing from libtiff _TIFFBuiltinCODECS
        return Err(
            if LIBTIFF_CODECS_GEOTIFF_READER_LACKS.contains(&compression) {
                Error::Unsupported(message)
            } else {
                Error::Format(message)
            },
        );
    }
    if samples == 0 {
        return Err(Error::Format("SamplesPerPixel is 0".into()));
    }
    if !matches!(planar, 1 | 2) {
        return Err(Error::Format(format!(
            "PlanarConfiguration {planar}, and tiff defines only 1 and 2"
        )));
    }
    let band_interleaved = planar == 2 && samples > 1;
    let image_codec = match compression {
        7 => Some("jpeg"),
        50001 => Some("webp"),
        _ => None,
    };
    if let Some(codec) = image_codec {
        if (format, bits) != (1, 8) {
            return Err(Error::Unsupported(format!(
                "{codec} compression with {bits} bit samples of format {format}, and CogReader \
                 reads jpeg and webp of 8 bit unsigned samples only"
            )));
        }
        if predictor != 1 {
            return Err(Error::Unsupported(format!(
                "predictor {predictor} with {codec} compression, and libtiff applies no \
                 predictor to jpeg or webp"
            )));
        }
    }
    if compression == 50001 && (band_interleaved || !matches!(samples, 3 | 4)) {
        return Err(Error::Unsupported(format!(
            "webp compression with {samples} samples per pixel and PlanarConfiguration {planar}, \
             and libtiff writes webp with 3 or 4 pixel-interleaved samples"
        )));
    }
    let jpeg = if compression == 7 {
        Some(jpeg_blocks(source, ifd, samples, band_interleaved)?)
    } else {
        None
    };
    let Some(sample_format) = read_format(bits, format) else {
        return Err(Error::Format(unread_layout(bits, format)));
    };
    let fax = match compression {
        2..=4 => Some(fax_settings(ifd, compression, tile_w, (bits, samples))?),
        _ => None,
    };
    let lerc = match compression {
        34887 => {
            // lerc codes whole 8 to 32 bit integers and floats, and libtiff applies no predictor to it
            if bits != sample_format.bytes() * 8 || !sample_format.fits_f64() || predictor != 1 {
                return Err(Error::Unsupported(format!(
                    "lerc compression with {bits} bit samples of format {format} and predictor \
                     {predictor}, and lerc codes 8 to 32 bit integers and floats without a predictor"
                )));
            }
            Some(lerc_blocks(&ifd.integers(source, 50674)?)?)
        }
        _ => None,
    };
    // libtiff PredictorSetup takes horizontal differencing on 8, 16, 32 and 64 bit samples of any format
    let predictor_ok = match predictor {
        1 => true,
        2 => matches!(bits, 8 | 16 | 32 | 64),
        3 => format == 3,
        _ => false,
    };
    if !predictor_ok {
        return Err(Error::Unsupported(format!(
            "predictor {predictor} not supported for {bits} bit samples of sample format {format}"
        )));
    }

    // GDAL_NODATA, an ascii number
    let nodata = if let Some(entry) = ifd.entry(42113) {
        let bytes = ifd.bytes(source, entry)?;
        let text: String = bytes
            .iter()
            .take_while(|&&b| b != 0)
            .map(|&b| b as char)
            .collect();
        Nodata::parse(sample_format, &text)
    } else {
        None
    };

    let color_map = ifd.integers(source, 320)?;
    let palette = if color_map.is_empty() {
        None
    } else {
        Some(color_map_entries(&color_map, bits)?)
    };

    // tiff StripOffsets and StripByteCounts, or TileOffsets and TileByteCounts
    let (offsets_tag, byte_counts_tag) = if striped { (273, 279) } else { (324, 325) };
    let tile_offsets = ifd.integers(source, offsets_tag)?;
    let tile_byte_counts = ifd.integers(source, byte_counts_tag)?;
    // tiff PlanarConfiguration 2 lists every block of the first band, then every block of the next
    let planes = if band_interleaved {
        samples as usize
    } else {
        1
    };
    let block_samples = if band_interleaved { 1 } else { samples };
    let expected_tiles = width
        .div_ceil(tile_w)
        .checked_mul(height.div_ceil(tile_h))
        .and_then(|blocks| blocks.checked_mul(planes));
    let block_bytes = tile_w
        .checked_mul(block_samples as usize)
        .and_then(|row_samples| row_samples.checked_mul(bits as usize))
        .and_then(|row_bits| row_bits.div_ceil(8).checked_mul(tile_h));
    let (Some(expected_tiles), Some(_)) = (expected_tiles, block_bytes) else {
        return Err(Error::Format(format!(
            "a {width} by {height} ifd in {tile_w} by {tile_h} blocks of {samples} samples counts \
             more blocks or bytes than memory addresses"
        )));
    };
    if tile_offsets.len() != expected_tiles || tile_byte_counts.len() != expected_tiles {
        return Err(Error::Unsupported(format!(
            "{} block offsets and {} block byte counts do not match image geometry \
             ({expected_tiles} blocks)",
            tile_offsets.len(),
            tile_byte_counts.len()
        )));
    }

    Ok(CogLevel {
        width,
        height,
        tile_width: tile_w,
        tile_height: tile_h,
        pixel_width,
        pixel_height,
        samples: samples as usize,
        tile_offsets,
        tile_byte_counts,
        compression: compression as u16,
        predictor: predictor as u16,
        bits,
        format,
        nodata,
        palette,
        mask: None,
        file: 0,
        striped,
        band_interleaved,
        south_up: false,
        jpeg,
        fax,
        lerc,
        byte_order: ifd.byte_order,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GdalMetadataItem {
    pub name: String,
    pub sample: Option<u32>,
    pub role: Option<String>,
    pub value: String,
}

#[derive(Debug, Clone)]
pub struct GeoTiffDirectory {
    pub layout: CogLevel,
    pub new_subfile_type: u32,
    pub planar_configuration: u16,
    pub photometric_interpretation: Option<u16>,
    pub model_pixel_scale: Option<[f64; 3]>,
    pub model_tiepoints: Vec<[f64; 6]>,
    pub model_transformation: Option<[f64; 16]>,
    pub geo_keys: GeoKeyDirectory,
    pub gdal_metadata: Vec<GdalMetadataItem>,
}

impl GeoTiffDirectory {
    pub fn gdal_metadata_item(&self, name: &str, sample: Option<u32>) -> Option<&str> {
        // grids.cpp GTiffGrid keeps the last item of each name and sample
        self.gdal_metadata
            .iter()
            .rev()
            .find(|item| item.name == name && item.sample == sample)
            .map(|item| item.value.as_str())
    }
}

pub struct GeoTiffDirectories<R: RangeRead> {
    source: R,
    directories: Vec<GeoTiffDirectory>,
}

pub struct DirectoriesBeforeRefusal<R: RangeRead> {
    pub readable: GeoTiffDirectories<R>,
    pub refusal: Option<Error>,
}

impl<R: RangeRead> GeoTiffDirectories<R> {
    pub fn open(source: R) -> Result<Self, Error> {
        let opened = Self::open_before_refusal(source)?;
        match opened.refusal {
            Some(refusal) => Err(refusal),
            None => Ok(opened.readable),
        }
    }

    pub fn open_before_refusal(source: R) -> Result<DirectoriesBeforeRefusal<R>, Error> {
        let mut directories = Vec::new();
        let mut refusal = None;
        for ifd in IfdChain::open(&source)? {
            match ifd.and_then(|ifd| read_directory(&source, &ifd)) {
                Ok(directory) => directories.push(directory),
                // proj GTiffHGridShiftSet::open returns the grids read before the first failing nextGrid or TIFFReadDirectory
                Err(stop @ Error::Format(_)) if !directories.is_empty() => {
                    refusal = Some(stop);
                    break;
                }
                Err(err) => return Err(err),
            }
        }
        if directories.is_empty() {
            return Err(Error::Format("tiff has no ifd".into()));
        }
        Ok(DirectoriesBeforeRefusal {
            readable: Self {
                source,
                directories,
            },
            refusal,
        })
    }

    pub fn directories(&self) -> &[GeoTiffDirectory] {
        &self.directories
    }

    pub fn read_window_typed(
        &self,
        index: usize,
        col0: usize,
        row0: usize,
        cols: usize,
        rows: usize,
    ) -> Result<Vec<TypedSamples>, Error> {
        let directory = self.directories.get(index).ok_or_else(|| {
            Error::InvalidInput(format!(
                "no ifd {index}, the tiff has {}",
                self.directories.len()
            ))
        })?;
        let window = PixelWindow {
            col0,
            row0,
            cols,
            rows,
        };
        read_typed(
            std::slice::from_ref(&self.source),
            &directory.layout,
            window,
        )
    }
}

// grids.cpp nextGrid refuses blocks over 64 * 1024 * 2014 bytes
const MAX_BLOCK_BYTES: usize = 64 * 1024 * 2014;

fn read_directory<R: RangeRead>(source: &R, ifd: &Ifd) -> Result<GeoTiffDirectory, Error> {
    let model_pixel_scale =
        fixed_doubles::<3>(doubles_tag(source, ifd, 33550)?, "ModelPixelScale")?;
    let model_transformation =
        fixed_doubles::<16>(doubles_tag(source, ifd, 34264)?, "ModelTransformation")?;
    let tiepoint_values = doubles_tag(source, ifd, 33922)?.unwrap_or_default();
    // geotiff ModelTiepoint lists raster I, J, K and model X, Y, Z for each tiepoint
    if tiepoint_values.len() % 6 != 0 {
        return Err(Error::Unsupported(format!(
            "ModelTiepoint holds {} values, and geotiff stores six per tiepoint",
            tiepoint_values.len()
        )));
    }
    let model_tiepoints = tiepoint_values.as_chunks::<6>().0.to_vec();
    let pixel_size = match (
        model_pixel_scale,
        model_tiepoints.is_empty(),
        model_transformation,
    ) {
        (Some(scale), false, _) => (scale[0], scale[1]),
        (_, _, Some(matrix)) => (matrix[0], -matrix[5]),
        _ => {
            return Err(Error::Format(
                "ifd has neither a ModelTransformation nor a ModelPixelScale with a ModelTiepoint"
                    .into(),
            ));
        }
    };
    let layout = parse_layout(source, ifd, pixel_size)?;
    // grids.cpp nextGrid refuses 64 bit integer and complex samples
    if !layout.sample_format().fits_f64() {
        return Err(Error::Format(format!(
            "ifd has {} samples, and PROJ reads no grid of them",
            layout.sample_format().name()
        )));
    }
    let block_bytes = layout.block_bytes();
    if block_bytes > MAX_BLOCK_BYTES {
        return Err(Error::Format(format!(
            "ifd blocks hold {block_bytes} bytes, and PROJ reads grid blocks of at most \
             {MAX_BLOCK_BYTES}"
        )));
    }
    let new_subfile_type = u32::try_from(ifd.integer(254, 0)?).map_err(|_| {
        Error::Unsupported("NewSubfileType does not fit the 32 bits of a LONG".into())
    })?;
    let photometric_interpretation = match ifd.entry(262) {
        Some(_) => Some(ifd.integer(262, 0)? as u16),
        None => None,
    };
    let gdal_metadata = match ascii_tag(source, ifd, 42112)? {
        Some(text) => gdal_metadata_items(&text)?,
        None => Vec::new(),
    };
    Ok(GeoTiffDirectory {
        new_subfile_type,
        planar_configuration: ifd.integer(284, 1)? as u16,
        photometric_interpretation,
        model_pixel_scale,
        model_tiepoints,
        model_transformation,
        geo_keys: read_geo_keys(source, ifd)?,
        gdal_metadata,
        layout,
    })
}

fn doubles_tag<R: RangeRead>(source: &R, ifd: &Ifd, tag: u16) -> Result<Option<Vec<f64>>, Error> {
    let Some(entry) = ifd.entry(tag) else {
        return Ok(None);
    };
    if entry.kind != 12 {
        return Err(Error::Unsupported(format!(
            "tag {tag} has tiff type {}, and geotiff stores it as DOUBLE (12)",
            entry.kind
        )));
    }
    Ok(Some(
        ifd.bytes(source, entry)?
            .as_chunks::<8>()
            .0
            .iter()
            .map(|bytes| ifd.byte_order.double(bytes))
            .collect(),
    ))
}

fn fixed_doubles<const N: usize>(
    values: Option<Vec<f64>>,
    tag_name: &str,
) -> Result<Option<[f64; N]>, Error> {
    values
        .map(|values| {
            <[f64; N]>::try_from(values).map_err(|values| {
                Error::Unsupported(format!(
                    "{tag_name} holds {} values, and geotiff defines {N}",
                    values.len()
                ))
            })
        })
        .transpose()
}

fn ascii_tag<R: RangeRead>(source: &R, ifd: &Ifd, tag: u16) -> Result<Option<String>, Error> {
    let Some(entry) = ifd.entry(tag) else {
        return Ok(None);
    };
    if entry.kind != 2 {
        return Err(Error::Unsupported(format!(
            "tag {tag} has tiff type {}, and gdal stores it as ASCII (2)",
            entry.kind
        )));
    }
    let mut bytes = ifd.bytes(source, entry)?;
    // tiff ends ascii values with a nul
    if let Some(end) = bytes.iter().position(|&byte| byte == 0) {
        bytes.truncate(end);
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| Error::Unsupported(format!("tag {tag} is not utf-8 text")))
}

fn xml_unescaped(text: &str) -> Result<String, Error> {
    const NAMED_ENTITIES: [(&str, char); 5] = [
        ("&lt;", '<'),
        ("&gt;", '>'),
        ("&amp;", '&'),
        ("&apos;", '\''),
        ("&quot;", '"'),
    ];
    let mut unescaped = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        unescaped.push_str(&rest[..at]);
        let entity = &rest[at..];
        // gdal CPLUnescapeString matches entities in any case
        let starts_with = |prefix: &str| {
            entity
                .get(..prefix.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        };
        if let Some(&(name, character)) =
            NAMED_ENTITIES.iter().find(|&&(name, _)| starts_with(name))
        {
            unescaped.push(character);
            rest = &entity[name.len()..];
            continue;
        }
        let (digits_at, radix) = if starts_with("&#x") {
            (3, 16)
        } else if starts_with("&#") {
            (2, 10)
        } else {
            // gdal CPLUnescapeString drops the text from an entity it does not know
            return Ok(unescaped);
        };
        let digits = &entity[digits_at..];
        let digits_end = digits
            .find(|character: char| !character.is_digit(radix))
            .unwrap_or(digits.len());
        if !digits[digits_end..].starts_with(';') {
            return Ok(unescaped);
        }
        // gdal CPLUnescapeString sums the code in an unsigned int that wraps
        let code = digits[..digits_end].chars().fold(0u32, |code, digit| {
            code.wrapping_mul(radix).wrapping_add(
                digit
                    .to_digit(radix)
                    .expect("digits_end stops at the first non-digit"),
            )
        });
        // gdal utf8fromwc writes nothing for code 0 and U+FFFD past U+10FFFF
        let decoded = match code {
            0 => None,
            0x11_0000.. => Some(char::REPLACEMENT_CHARACTER),
            code => Some(char::from_u32(code).ok_or_else(|| {
                Error::Unsupported(format!(
                    "GDAL_METADATA references the surrogate code point {code:#x}, which gdal \
                     writes as invalid utf-8"
                ))
            })?),
        };
        unescaped.extend(decoded);
        rest = &digits[digits_end + 1..];
    }
    unescaped.push_str(rest);
    Ok(unescaped)
}

fn gdal_metadata_items(text: &str) -> Result<Vec<GdalMetadataItem>, Error> {
    let mut items = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("<Item ") {
        let item = &rest[start..];
        let tag_end = item
            .find('>')
            .ok_or_else(|| Error::Unsupported("GDAL_METADATA ends inside an <Item tag".into()))?;
        let tag = &item[..tag_end];
        let after_tag = &item[tag_end + 1..];
        let value_end = after_tag.find('<').ok_or_else(|| {
            Error::Unsupported(format!(
                "GDAL_METADATA item value has no closing tag: {tag}>"
            ))
        })?;
        let name = item_attribute(tag, "name")?
            .ok_or_else(|| Error::Unsupported(format!("GDAL_METADATA item has no name: {tag}>")))?;
        let sample = item_attribute(tag, "sample")?
            .map(|sample| {
                sample.parse::<u32>().map_err(|_| {
                    Error::Unsupported(format!(
                        "GDAL_METADATA item {name} has sample {sample:?}, not a band index"
                    ))
                })
            })
            .transpose()?;
        let role = item_attribute(tag, "role")?;
        // gdal cpl_minixml skips white space before element text, and GTiffDataset drops items with no text
        let text = after_tag[..value_end].trim_start_matches(|character: char| {
            matches!(character, ' ' | '\t' | '\n' | '\x0B' | '\x0C' | '\r')
        });
        rest = &after_tag[value_end..];
        if text.is_empty() {
            continue;
        }
        // gdal decodes entities in CPLParseXMLString and again in GTiffDataset metadata loading
        let value = xml_unescaped(&xml_unescaped(text)?)?;
        items.push(GdalMetadataItem {
            name,
            sample,
            role,
            value,
        });
    }
    Ok(items)
}

fn item_attribute(tag: &str, attribute: &str) -> Result<Option<String>, Error> {
    let marker = format!("{attribute}=\"");
    let Some(start) = tag.find(&marker) else {
        return Ok(None);
    };
    let value = &tag[start + marker.len()..];
    let end = value.find('"').ok_or_else(|| {
        Error::Unsupported(format!(
            "GDAL_METADATA item {attribute} has no closing quote: {tag}>"
        ))
    })?;
    // gdal cpl_minixml decodes entities in attribute values once
    xml_unescaped(&value[..end]).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::io::Write;

    // pixel scale (24) + tiepoint (48)
    const GEO_ARRAY_BYTES: usize = 24 + 48;
    const INLINE_BYTES: usize = 4;
    // 4-short header plus GTModelType, GTRasterType and the crs key
    const GEO_KEY_SHORTS: usize = 4 + 3 * 4;
    const GEO_BYTES: usize = GEO_ARRAY_BYTES + GEO_KEY_SHORTS * 2;

    fn push_u16(buf: &mut Vec<u8>, v: u16) {
        buf.extend_from_slice(&v.to_le_bytes());
    }

    fn push_u32(buf: &mut Vec<u8>, v: u32) {
        buf.extend_from_slice(&v.to_le_bytes());
    }

    fn push_entry(buf: &mut Vec<u8>, tag: u16, data_type: u16, count: u32, value: u32) {
        push_u16(buf, tag);
        push_u16(buf, data_type);
        push_u32(buf, count);
        push_u32(buf, value);
    }

    struct RecordingReader<'a> {
        data: &'a [u8],
        fetched: Cell<usize>,
    }

    impl RangeRead for RecordingReader<'_> {
        fn read_range(&self, offset: u64, len: u64) -> Result<Vec<u8>, Error> {
            self.fetched.set(self.fetched.get() + len as usize);
            self.data.read_range(offset, len)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_test_tiff(
        width: u32,
        height: u32,
        bits: u32,
        format: u32,
        compression: u16,
        predictor: u16,
        nodata: Option<&str>,
        tile: &[u8],
    ) -> Vec<u8> {
        let nod: Option<Vec<u8>> = nodata.map(|s| {
            let mut v = s.as_bytes().to_vec();
            v.push(0);
            v
        });
        let n: u32 = if nod.is_some() { 16 } else { 15 };
        let aux = 8 + 2 + n * 12 + 4;
        let (scale_off, tp_off, gk_off, nod_off) = (aux, aux + 24, aux + 72, aux + 88);
        let nod_stored = nod.as_ref().filter(|v| v.len() > 4);
        let tile_off = nod_off + nod_stored.map_or(0, |v| v.len() as u32);

        let mut buf = Vec::new();
        buf.extend_from_slice(b"II");
        push_u16(&mut buf, 42);
        push_u32(&mut buf, 8);
        push_u16(&mut buf, n as u16);
        push_entry(&mut buf, 256, 3, 1, width);
        push_entry(&mut buf, 257, 3, 1, height);
        push_entry(&mut buf, 258, 3, 1, bits);
        push_entry(&mut buf, 259, 3, 1, u32::from(compression));
        push_entry(&mut buf, 262, 3, 1, 1);
        push_entry(&mut buf, 277, 3, 1, 1);
        push_entry(&mut buf, 317, 3, 1, u32::from(predictor));
        push_entry(&mut buf, 322, 3, 1, width);
        push_entry(&mut buf, 323, 3, 1, height);
        push_entry(&mut buf, 324, 4, 1, tile_off);
        push_entry(&mut buf, 325, 4, 1, tile.len() as u32);
        push_entry(&mut buf, 339, 3, 1, format);
        push_entry(&mut buf, 33550, 12, 3, scale_off);
        push_entry(&mut buf, 33922, 12, 6, tp_off);
        push_entry(&mut buf, 34735, 3, 8, gk_off);
        if let Some(v) = &nod {
            let value = if v.len() <= 4 {
                let mut b = [0u8; 4];
                b[..v.len()].copy_from_slice(v);
                u32::from_le_bytes(b)
            } else {
                nod_off
            };
            push_entry(&mut buf, 42113, 2, v.len() as u32, value);
        }
        push_u32(&mut buf, 0);

        for v in [1.0f64, 1.0, 0.0] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for v in [0.0f64, 0.0, 0.0, 5.0, 55.0, 0.0] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for v in [1u16, 1, 0, 1, 2048, 0, 1, 4326] {
            push_u16(&mut buf, v);
        }
        if let Some(v) = nod_stored {
            buf.extend_from_slice(v);
        }
        buf.extend_from_slice(tile);
        buf
    }

    fn zlib(bytes: &[u8]) -> Vec<u8> {
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(bytes).unwrap();
        enc.finish().unwrap()
    }

    fn read_all(bytes: &[u8], w: usize, h: usize) -> Vec<f64> {
        let reader = CogReader::open(bytes).unwrap();
        reader.read_window(0, 0, 0, w, h).unwrap()
    }

    #[test]
    fn uint16_and_int16_tiles_decode() {
        let vals: Vec<u16> = (0..256u16).map(|i| i * 17 % 991).collect();
        let raw: Vec<u8> = vals.iter().flat_map(|v| v.to_le_bytes()).collect();
        let tiff = build_test_tiff(16, 16, 16, 1, 1, 1, None, &raw);
        let got = read_all(&tiff, 16, 16);
        for (g, v) in got.iter().zip(&vals) {
            assert_eq!(*g, f64::from(*v));
        }

        let vals: Vec<i16> = (0..256i32).map(|i| (i * 89 % 1000 - 500) as i16).collect();
        let raw: Vec<u8> = vals.iter().flat_map(|v| v.to_le_bytes()).collect();
        let tiff = build_test_tiff(16, 16, 16, 2, 1, 1, None, &raw);
        let got = read_all(&tiff, 16, 16);
        for (g, v) in got.iter().zip(&vals) {
            assert_eq!(*g, f64::from(*v));
        }
    }

    #[test]
    fn float32_tile_decodes() {
        let vals: Vec<f32> = (0..256).map(|i| i as f32 * 1.25 - 100.5).collect();
        let raw: Vec<u8> = vals.iter().flat_map(|v| v.to_le_bytes()).collect();
        let tiff = build_test_tiff(16, 16, 32, 3, 1, 1, None, &raw);
        let got = read_all(&tiff, 16, 16);
        for (g, v) in got.iter().zip(&vals) {
            assert_eq!(*g, f64::from(*v));
        }
    }

    #[test]
    fn horizontal_predictor_deflate_uint16_decodes() {
        let vals: Vec<u16> = (0..256u16).map(|i| 1000 + (i % 16) * 3 + i / 16).collect();
        let mut diffed = Vec::with_capacity(256);
        for row in vals.chunks(16) {
            diffed.push(row[0]);
            for i in 1..16 {
                diffed.push(row[i].wrapping_sub(row[i - 1]));
            }
        }
        let raw: Vec<u8> = diffed.iter().flat_map(|v| v.to_le_bytes()).collect();
        let tiff = build_test_tiff(16, 16, 16, 1, 8, 2, None, &zlib(&raw));
        let got = read_all(&tiff, 16, 16);
        for (g, v) in got.iter().zip(&vals) {
            assert_eq!(*g, f64::from(*v));
        }
    }

    #[test]
    fn floating_point_predictor_decodes() {
        let vals: Vec<f32> = (0..256).map(|i| (i as f32).sin() * 500.0).collect();
        let width = 16usize;
        let mut encoded = Vec::new();
        for row in vals.chunks(width) {
            // byte planes, most significant first, then forward differencing
            let mut planes = vec![0u8; width * 4];
            for (i, v) in row.iter().enumerate() {
                for (k, b) in v.to_be_bytes().iter().enumerate() {
                    planes[k * width + i] = *b;
                }
            }
            for i in (1..planes.len()).rev() {
                planes[i] = planes[i].wrapping_sub(planes[i - 1]);
            }
            encoded.extend_from_slice(&planes);
        }
        let tiff = build_test_tiff(16, 16, 32, 3, 8, 3, None, &zlib(&encoded));
        let got = read_all(&tiff, 16, 16);
        for (g, v) in got.iter().zip(&vals) {
            assert_eq!(*g, f64::from(*v));
        }
    }

    #[test]
    fn nodata_maps_to_nan_inline_and_stored() {
        // short ascii fits in the value field
        let vals: Vec<u16> = (0..256u16)
            .map(|i| if i.is_multiple_of(7) { 0 } else { i })
            .collect();
        let raw: Vec<u8> = vals.iter().flat_map(|v| v.to_le_bytes()).collect();
        let tiff = build_test_tiff(16, 16, 16, 1, 1, 1, Some("0"), &raw);
        let got = read_all(&tiff, 16, 16);
        for (g, v) in got.iter().zip(&vals) {
            if *v == 0 {
                assert!(g.is_nan(), "nodata value survived: {g}");
            } else {
                assert_eq!(*g, f64::from(*v));
            }
        }

        // long ascii goes through the offset path
        let vals: Vec<f32> = (0..256)
            .map(|i| if i % 5 == 0 { -9999.25 } else { i as f32 })
            .collect();
        let raw: Vec<u8> = vals.iter().flat_map(|v| v.to_le_bytes()).collect();
        let tiff = build_test_tiff(16, 16, 32, 3, 1, 1, Some("-9999.25"), &raw);
        let got = read_all(&tiff, 16, 16);
        for (i, (g, v)) in got.iter().zip(&vals).enumerate() {
            if i.is_multiple_of(5) {
                assert!(g.is_nan());
            } else {
                assert_eq!(*g, f64::from(*v));
            }
        }
    }

    #[test]
    fn float32_nodata_narrows_to_float_and_blanks_the_cells_holding_it() {
        let f32_sample = |i: i32| if i % 3 == 0 { -88.888f32 } else { i as f32 };
        let f64_sample = |i: i32| if i % 3 == 0 { -88.888f64 } else { f64::from(i) };
        let f32_raw: Vec<u8> = (0..256).flat_map(|i| f32_sample(i).to_le_bytes()).collect();
        let f64_raw: Vec<u8> = (0..256).flat_map(|i| f64_sample(i).to_le_bytes()).collect();
        for (bits, text, raw, nodata) in [
            (32, "-88.888", &f32_raw, f64::from(-88.888f32)),
            (32, "-88.88800048828125", &f32_raw, f64::from(-88.888f32)),
            (64, "-88.888", &f64_raw, -88.888),
        ] {
            let tiff = build_test_tiff(16, 16, bits, 3, 1, 1, Some(text), raw);
            let reader = CogReader::open(tiff.as_slice()).unwrap();
            assert_eq!(
                reader.levels()[0].nodata(),
                Some(Nodata::F64(nodata)),
                "{bits} bit {text}"
            );
            let window = reader.read_window(0, 0, 0, 16, 16).unwrap();
            for (index, got) in window.iter().enumerate() {
                assert_eq!(
                    got.is_nan(),
                    index % 3 == 0,
                    "{bits} bit {text} sample {index} is {got}"
                );
            }
        }
    }

    #[test]
    fn typed_float_reads_return_stored_samples_and_only_the_f64_read_blanks_nodata() {
        let values: Vec<f64> = (0..256)
            .map(|i| match i % 5 {
                0 => -32768.0,
                1 => f64::NAN,
                _ => f64::from(i),
            })
            .collect();
        let f32_raw: Vec<u8> = values
            .iter()
            .flat_map(|&v| (v as f32).to_le_bytes())
            .collect();
        let f64_raw: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        for (bits, raw) in [(32, f32_raw), (64, f64_raw)] {
            let tiff = build_test_tiff(16, 16, bits, 3, 1, 1, Some("-32768"), &raw);
            let reader = CogReader::open(tiff.as_slice()).unwrap();
            let typed = reader.read_window_typed(0, 0, 0, 16, 16).unwrap();
            assert!(matches!(
                (bits, &typed[0]),
                (32, TypedSamples::F32(_)) | (64, TypedSamples::F64(_))
            ));
            let stored = typed[0].widened().unwrap();
            let blanked = reader.read_window(0, 0, 0, 16, 16).unwrap();
            for (index, &want) in values.iter().enumerate() {
                let got = stored[index];
                assert!(
                    same_value(got, want),
                    "{bits} bit typed sample {index} is {got}"
                );
                let want_blanked = if want == -32768.0 { f64::NAN } else { want };
                let got = blanked[index];
                assert!(
                    same_value(got, want_blanked),
                    "{bits} bit sample {index} is {got}"
                );
            }
            let edge = reader.read_window_typed(0, 14, 15, 3, 1).unwrap()[0]
                .widened()
                .unwrap();
            assert_eq!(edge, vec![254.0, -32768.0, -32768.0], "{bits} bit edge");

            let sparse = build_test_tiff(16, 16, bits, 3, 8, 1, Some("-32768"), &[]);
            let reader = CogReader::open(NoEmptyRanges(sparse.as_slice())).unwrap();
            let typed = reader.read_window_typed(0, 0, 0, 16, 16).unwrap();
            assert_eq!(
                typed[0].widened().unwrap(),
                vec![-32768.0; 256],
                "{bits} bit sparse tile"
            );
        }
    }

    fn assert_close(got: &[f64], want: &[f64], what: &str) {
        assert_eq!(got.len(), want.len(), "{what}: length");
        for (i, (g, w)) in got.iter().zip(want).enumerate() {
            assert!((g - w).abs() < 1e-12, "{what}: {g} vs {w} at {i}");
        }
    }

    fn build_banded_tiff(
        width: u32,
        height: u32,
        bits: &[u16],
        formats: &[u16],
        planar: u16,
        predictor: u16,
        blocks: &[Vec<u8>],
    ) -> Vec<u8> {
        let samples = bits.len() as u32;
        let block_count = blocks.len() as u32;
        let n: u32 = 16;
        let aux = 8 + 2 + n * 12 + 4;
        let (scale_off, tp_off, gk_off) = (aux, aux + 24, aux + 72);
        let arrays_off = aux + 88;
        let block_arrays_off = arrays_off + if samples > 2 { samples * 4 } else { 0 };
        let mut data_off = block_arrays_off + if block_count > 1 { block_count * 8 } else { 0 };
        let mut offsets = Vec::new();
        for block in blocks {
            offsets.push(data_off);
            data_off += block.len() as u32;
        }
        let byte_counts: Vec<u32> = blocks.iter().map(|block| block.len() as u32).collect();
        let (offsets_value, counts_value) = if block_count == 1 {
            (offsets[0], byte_counts[0])
        } else {
            (block_arrays_off, block_arrays_off + block_count * 4)
        };
        let pack = |v: &[u16]| -> u32 {
            let hi = v.get(1).copied().unwrap_or(0);
            u32::from(v[0]) | (u32::from(hi) << 16)
        };

        let mut buf = Vec::new();
        buf.extend_from_slice(b"II");
        push_u16(&mut buf, 42);
        push_u32(&mut buf, 8);
        push_u16(&mut buf, n as u16);
        push_entry(&mut buf, 256, 3, 1, width);
        push_entry(&mut buf, 257, 3, 1, height);
        let bits_value = if samples > 2 { arrays_off } else { pack(bits) };
        push_entry(&mut buf, 258, 3, samples, bits_value);
        push_entry(&mut buf, 259, 3, 1, 1);
        push_entry(&mut buf, 262, 3, 1, 1);
        push_entry(&mut buf, 277, 3, 1, samples);
        push_entry(&mut buf, 284, 3, 1, u32::from(planar));
        push_entry(&mut buf, 317, 3, 1, u32::from(predictor));
        push_entry(&mut buf, 322, 3, 1, width);
        push_entry(&mut buf, 323, 3, 1, height);
        push_entry(&mut buf, 324, 4, block_count, offsets_value);
        push_entry(&mut buf, 325, 4, block_count, counts_value);
        let formats_value = if samples > 2 {
            arrays_off + samples * 2
        } else {
            pack(formats)
        };
        push_entry(&mut buf, 339, 3, samples, formats_value);
        push_entry(&mut buf, 33550, 12, 3, scale_off);
        push_entry(&mut buf, 33922, 12, 6, tp_off);
        push_entry(&mut buf, 34735, 3, 8, gk_off);
        push_u32(&mut buf, 0);

        for v in [1.0f64, 1.0, 0.0] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for v in [0.0f64, 0.0, 0.0, 5.0, 55.0, 0.0] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for v in [1u16, 1, 0, 1, 2048, 0, 1, 4326] {
            push_u16(&mut buf, v);
        }
        if samples > 2 {
            for v in bits.iter().chain(formats) {
                push_u16(&mut buf, *v);
            }
        }
        if block_count > 1 {
            for value in offsets.iter().chain(&byte_counts) {
                push_u32(&mut buf, *value);
            }
        }
        for block in blocks {
            buf.extend_from_slice(block);
        }
        buf
    }

    #[test]
    fn foreign_multi_band_tile_deinterleaves() {
        // three uint16 bands, pixel-interleaved
        let pixels = 16 * 16;
        let bands: Vec<Vec<u16>> = (0..3)
            .map(|b| (0..pixels).map(|i| (i * 7 + b * 3000) as u16).collect())
            .collect();
        let mut raw = Vec::new();
        for p in 0..pixels {
            for band in &bands {
                raw.extend_from_slice(&band[p].to_le_bytes());
            }
        }
        let tiff = build_banded_tiff(16, 16, &[16; 3], &[1; 3], 1, 1, &[raw]);
        let reader = CogReader::open(tiff.as_slice()).unwrap();
        let got = reader.read_window_bands(0, 0, 0, 16, 16).unwrap();
        assert_eq!(got.len(), 3);
        for (b, band) in bands.iter().enumerate() {
            let want: Vec<f64> = band.iter().map(|&v| f64::from(v)).collect();
            assert_close(&got[b], &want, &format!("band {b}"));
        }
    }

    fn open_err(bytes: &[u8]) -> String {
        match CogReader::open(bytes) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("expected open to reject this file"),
        }
    }

    #[test]
    fn mismatched_sample_layouts_error_at_open() {
        let raw = vec![0u8; 16 * 16 * 2 * 8];
        // two samples, one 64-bit and one 32-bit, packed in the value field
        let tiff = build_banded_tiff(16, 16, &[64, 32], &[3, 3], 1, 1, &[raw]);
        let err = open_err(&tiff);
        assert!(err.contains("BitsPerSample"), "{err}");

        // three samples, formats read from the offset array
        let raw = vec![0u8; 16 * 16 * 3 * 8];
        let tiff = build_banded_tiff(16, 16, &[64; 3], &[3, 3, 1], 1, 1, &[raw]);
        let err = open_err(&tiff);
        assert!(err.contains("SampleFormat"), "{err}");
    }

    #[test]
    fn band_interleaved_tiles_read_each_band_from_its_own_block() {
        let pixels = 16 * 16;
        let bands: Vec<Vec<u16>> = (0..3)
            .map(|b| (0..pixels).map(|i| (i * 7 + b * 3000) as u16).collect())
            .collect();
        let blocks: Vec<Vec<u8>> = bands
            .iter()
            .map(|band| band.iter().flat_map(|v| v.to_le_bytes()).collect())
            .collect();
        let tiff = build_banded_tiff(16, 16, &[16; 3], &[1; 3], 2, 1, &blocks);
        let reader = CogReader::open(tiff.as_slice()).unwrap();
        let got = reader.read_window_typed(0, 3, 5, 10, 9).unwrap();
        assert_eq!(got.len(), 3);
        for (b, band) in bands.iter().enumerate() {
            let TypedSamples::U16 { values, .. } = &got[b] else {
                panic!("a 16 bit unsigned tiff reads as U16");
            };
            for row in 0..9 {
                for col in 0..10 {
                    assert_eq!(
                        values[row * 10 + col],
                        band[(row + 5) * 16 + col + 3],
                        "band {b} row {row} col {col}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_floating_point_predictor_over_pixel_interleaved_bands_reads_each_band() {
        let (side, bands) = (16usize, 3usize);
        let values: Vec<f32> = (0..side * side * bands)
            .map(|i| (i as f32 * 0.37).sin() * 900.0 + (i % bands) as f32 * 2000.0)
            .collect();
        let raw: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let tile = with_predictor(&raw, 3, side, bands, 4);
        let tiff = build_banded_tiff(16, 16, &[32; 3], &[3; 3], 1, 3, &[tile]);
        let reader = CogReader::open(tiff.as_slice()).unwrap();
        let got = reader.read_window_bands(0, 0, 0, side, side).unwrap();
        for (band, got_band) in got.iter().enumerate() {
            let want: Vec<f64> = values
                .iter()
                .skip(band)
                .step_by(bands)
                .map(|&v| f64::from(v))
                .collect();
            assert_eq!(*got_band, want, "band {band}");
        }
    }

    fn build_bigtiff_u16(width: u32, height: u32, tile_side: u32, tiles: &[Vec<u8>]) -> Vec<u8> {
        let tile_count = tiles.len() as u64;
        let entry_count = 15u64;
        let aux = 16 + 8 + entry_count * 20 + 8;
        let (scale_at, tiepoint_at, geokeys_at) = (aux, aux + 24, aux + 72);
        let (offsets_at, counts_at) = (aux + 88, aux + 88 + tile_count * 8);
        let mut tile_at = counts_at + tile_count * 8;
        let mut offsets = Vec::new();
        for tile in tiles {
            offsets.push(tile_at);
            tile_at += tile.len() as u64;
        }
        let mut nodata = [0u8; 8];
        nodata[..5].copy_from_slice(b"9999\0");

        let mut buf = Vec::new();
        buf.extend_from_slice(b"II");
        push_u16(&mut buf, 43);
        push_u16(&mut buf, 8);
        push_u16(&mut buf, 0);
        buf.extend_from_slice(&16u64.to_le_bytes());
        buf.extend_from_slice(&entry_count.to_le_bytes());
        let mut entry = |tag: u16, kind: u16, count: u64, value: [u8; 8]| {
            push_u16(&mut buf, tag);
            push_u16(&mut buf, kind);
            buf.extend_from_slice(&count.to_le_bytes());
            buf.extend_from_slice(&value);
        };
        let short = |value: u32| u64::from(value).to_le_bytes();
        entry(256, 3, 1, short(width));
        entry(257, 3, 1, short(height));
        entry(258, 3, 1, short(16));
        entry(259, 3, 1, short(1));
        entry(262, 3, 1, short(1));
        entry(277, 3, 1, short(1));
        entry(322, 3, 1, short(tile_side));
        entry(323, 3, 1, short(tile_side));
        entry(324, 16, tile_count, offsets_at.to_le_bytes());
        entry(325, 16, tile_count, counts_at.to_le_bytes());
        entry(339, 3, 1, short(1));
        entry(33550, 12, 3, scale_at.to_le_bytes());
        entry(33922, 12, 6, tiepoint_at.to_le_bytes());
        entry(34735, 3, 8, geokeys_at.to_le_bytes());
        entry(42113, 2, 5, nodata);
        buf.extend_from_slice(&0u64.to_le_bytes());

        for v in [1.0f64, 1.0, 0.0] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for v in [0.0f64, 0.0, 0.0, 5.0, 55.0, 0.0] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for v in [1u16, 1, 0, 1, 2048, 0, 1, 4326] {
            push_u16(&mut buf, v);
        }
        for value in &offsets {
            buf.extend_from_slice(&value.to_le_bytes());
        }
        for tile in tiles {
            buf.extend_from_slice(&(tile.len() as u64).to_le_bytes());
        }
        for tile in tiles {
            buf.extend_from_slice(tile);
        }
        buf
    }

    #[test]
    fn a_bigtiff_reads_its_long8_tile_offsets_inline_nodata_and_crs() {
        let (width, height, side) = (16usize, 8usize, 8usize);
        let values: Vec<u16> = (0..width * height)
            .map(|i| if i % 9 == 4 { 9999 } else { i as u16 * 3 })
            .collect();
        let tiles: Vec<Vec<u8>> = (0..2)
            .map(|tile_column| {
                (0..side)
                    .flat_map(|row| {
                        let start = row * width + tile_column * side;
                        values[start..start + side].to_vec()
                    })
                    .flat_map(|value| value.to_le_bytes())
                    .collect()
            })
            .collect();
        let tiff = build_bigtiff_u16(width as u32, height as u32, side as u32, &tiles);
        let reader = CogReader::open(tiff.as_slice()).unwrap();
        assert_eq!(reader.meta().unwrap().geo_keys.epsg(), Some(4326));
        assert_eq!(reader.levels()[0].nodata(), Some(Nodata::F64(9999.0)));
        let got = reader.read_window(0, 0, 0, width, height).unwrap();
        for (index, (&read, &stored)) in got.iter().zip(&values).enumerate() {
            if stored == 9999 {
                assert!(read.is_nan(), "pixel {index} holds nodata and reads {read}");
            } else {
                assert_eq!(read, f64::from(stored), "pixel {index}");
            }
        }
    }

    struct Ifd {
        offset: u32,
        entries: Vec<(u16, u16, u32, u32)>,
    }

    impl Ifd {
        fn entry(&self, tag: u16) -> Option<(u16, u32, u32)> {
            self.entries
                .iter()
                .find(|e| e.0 == tag)
                .map(|&(_, ty, count, value)| (ty, count, value))
        }

        fn value(&self, tag: u16) -> Option<u32> {
            self.entry(tag).map(|(_, _, value)| value)
        }
    }

    fn u16_at(data: &[u8], at: usize) -> u16 {
        u16::from_le_bytes(data[at..at + 2].try_into().unwrap())
    }

    fn u32_at(data: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
    }

    fn ifd_chain(data: &[u8]) -> Vec<Ifd> {
        let mut chain = Vec::new();
        let mut next = u32_at(data, 4);
        while next != 0 {
            let at = next as usize;
            let count = u16_at(data, at) as usize;
            let entries = (0..count)
                .map(|i| {
                    let e = at + 2 + i * 12;
                    (
                        u16_at(data, e),
                        u16_at(data, e + 2),
                        u32_at(data, e + 4),
                        u32_at(data, e + 8),
                    )
                })
                .collect();
            chain.push(Ifd {
                offset: next,
                entries,
            });
            next = u32_at(data, at + 2 + count * 12);
        }
        chain
    }

    const GDAL_SHAPED_TILE_SIDE: u32 = 64;
    const GDAL_SHAPED_ORIGIN: (f64, f64) = (7.0, 47.0);
    const GDAL_SHAPED_SCALE: (f64, f64) = (0.5, 0.25);
    const PIXEL_IS_AREA: u16 = 1;
    const PIXEL_IS_POINT: u16 = 2;

    struct GdalShapedIfd {
        width: u32,
        height: u32,
        new_subfile_type: u32,
        bits: u32,
        sample: u8,
    }

    fn gdal_image(width: u32, height: u32, new_subfile_type: u32, sample: u8) -> GdalShapedIfd {
        GdalShapedIfd {
            width,
            height,
            new_subfile_type,
            bits: 8,
            sample,
        }
    }

    fn gdal_mask(width: u32, height: u32, new_subfile_type: u32, bits: u32) -> GdalShapedIfd {
        GdalShapedIfd {
            width,
            height,
            new_subfile_type,
            bits,
            sample: 255,
        }
    }

    fn build_gdal_shaped_tiff(ifds: &[GdalShapedIfd], raster_type: u16) -> Vec<u8> {
        let side = GDAL_SHAPED_TILE_SIDE;
        let entries_of = |index: usize, ifd: &GdalShapedIfd| -> u32 {
            let geo_entries = if index == 0 { 3 } else { 0 };
            11 + u32::from(ifd.new_subfile_type != 0) + geo_entries
        };
        let ifd_bytes: Vec<u32> = ifds
            .iter()
            .enumerate()
            .map(|(index, ifd)| {
                let geo_bytes = if index == 0 { GEO_BYTES as u32 } else { 0 };
                2 + entries_of(index, ifd) * 12 + 4 + geo_bytes
            })
            .collect();
        let tile_bytes = |ifd: &GdalShapedIfd| side * side * ifd.bits / 8;

        let mut buf = Vec::new();
        buf.extend_from_slice(b"II");
        push_u16(&mut buf, 42);
        push_u32(&mut buf, 8);
        let mut tile_at = 8 + ifd_bytes.iter().sum::<u32>();
        for (index, ifd) in ifds.iter().enumerate() {
            let start = buf.len() as u32;
            let entries = entries_of(index, ifd);
            let is_mask = ifd.new_subfile_type & 4 != 0;
            push_u16(&mut buf, entries as u16);
            if ifd.new_subfile_type != 0 {
                push_entry(&mut buf, 254, 4, 1, ifd.new_subfile_type);
            }
            push_entry(&mut buf, 256, 3, 1, ifd.width);
            push_entry(&mut buf, 257, 3, 1, ifd.height);
            push_entry(&mut buf, 258, 3, 1, ifd.bits);
            push_entry(&mut buf, 259, 3, 1, 1);
            push_entry(&mut buf, 262, 3, 1, if is_mask { 4 } else { 1 });
            push_entry(&mut buf, 277, 3, 1, 1);
            push_entry(&mut buf, 322, 3, 1, side);
            push_entry(&mut buf, 323, 3, 1, side);
            push_entry(&mut buf, 324, 4, 1, tile_at);
            push_entry(&mut buf, 325, 4, 1, tile_bytes(ifd));
            push_entry(&mut buf, 339, 3, 1, 1);
            tile_at += tile_bytes(ifd);
            let aux = start + 2 + entries * 12 + 4;
            // gdal GTIFFWriteDirectory writes no geo tags on overview and mask ifds
            if index == 0 {
                push_entry(&mut buf, 33550, 12, 3, aux);
                push_entry(&mut buf, 33922, 12, 6, aux + 24);
                push_entry(&mut buf, 34735, 3, GEO_KEY_SHORTS as u32, aux + 72);
            }
            let is_last = index + 1 == ifds.len();
            push_u32(&mut buf, if is_last { 0 } else { start + ifd_bytes[index] });
            if index == 0 {
                for v in [GDAL_SHAPED_SCALE.0, GDAL_SHAPED_SCALE.1, 0.0] {
                    buf.extend_from_slice(&v.to_le_bytes());
                }
                let (x, y) = GDAL_SHAPED_ORIGIN;
                for v in [0.0, 0.0, 0.0, x, y, 0.0] {
                    buf.extend_from_slice(&v.to_le_bytes());
                }
                for v in [
                    1,
                    1,
                    0,
                    3,
                    1024,
                    0,
                    1,
                    2,
                    1025,
                    0,
                    1,
                    raster_type,
                    2048,
                    0,
                    1,
                    4326,
                ] {
                    push_u16(&mut buf, v);
                }
            }
        }
        for ifd in ifds {
            buf.resize(buf.len() + tile_bytes(ifd) as usize, ifd.sample);
        }
        buf
    }

    #[test]
    fn overviews_without_a_scale_tag_are_sized_from_the_full_image_and_selected() {
        let tiff = build_gdal_shaped_tiff(
            &[
                gdal_image(64, 64, 0, 10),
                gdal_image(32, 32, 1, 20),
                gdal_image(16, 16, 1, 30),
            ],
            PIXEL_IS_AREA,
        );
        let reader = CogReader::open(tiff.as_slice()).unwrap();
        let widths: Vec<f64> = reader.levels().iter().map(|l| l.pixel_width).collect();
        let heights: Vec<f64> = reader.levels().iter().map(|l| l.pixel_height).collect();
        assert_eq!(widths, vec![0.5, 1.0, 2.0]);
        assert_eq!(heights, vec![0.25, 0.5, 1.0]);

        assert_eq!(reader.select_level(0.5), 0);
        assert_eq!(reader.select_level(1.4), 1);
        assert_eq!(reader.select_level(100.0), 2);
        let window = reader
            .read_window(reader.select_level(1.4), 0, 0, 4, 4)
            .unwrap();
        assert_eq!(window, [20.0; 16]);
    }

    #[test]
    fn untagged_overview_pixel_size_is_the_ratio_of_the_dimensions_on_each_axis() {
        let tiff = build_gdal_shaped_tiff(
            &[gdal_image(33, 21, 0, 10), gdal_image(17, 11, 1, 20)],
            PIXEL_IS_AREA,
        );
        let reader = CogReader::open(tiff.as_slice()).unwrap();
        let overview = &reader.levels()[1];
        assert_close(
            &[overview.pixel_width, overview.pixel_height],
            &[0.5 * 33.0 / 17.0, 0.25 * 21.0 / 11.0],
            "overview pixel size",
        );
    }

    #[test]
    fn uncompressed_masks_of_either_bit_depth_apply_to_their_own_level() {
        for mask_bits in [1, 8] {
            let tiff = build_gdal_shaped_tiff(
                &[
                    gdal_image(64, 64, 0, 10),
                    GdalShapedIfd {
                        sample: 0,
                        ..gdal_mask(64, 64, 4, mask_bits)
                    },
                    gdal_image(32, 32, 1, 20),
                    gdal_mask(32, 32, 5, mask_bits),
                ],
                PIXEL_IS_AREA,
            );
            let reader = CogReader::open(tiff.as_slice()).unwrap();
            assert_eq!(reader.levels().len(), 2, "{mask_bits} bit");
            let full = reader.read_window(0, 0, 0, 4, 4).unwrap();
            assert!(full.iter().all(|value| value.is_nan()), "{mask_bits} bit");
            let overview = reader.read_window(1, 0, 0, 4, 4).unwrap();
            assert_eq!(overview, [20.0; 16], "{mask_bits} bit");
        }
    }

    #[test]
    fn open_refuses_masks_it_cannot_apply_to_every_level() {
        let full_image = || gdal_image(64, 64, 0, 10);
        let overview_image = || gdal_image(32, 32, 1, 20);
        let refused = [
            (
                "overview mask only",
                vec![full_image(), overview_image(), gdal_mask(32, 32, 5, 1)],
            ),
            (
                "full resolution mask only",
                vec![full_image(), gdal_mask(64, 64, 4, 1), overview_image()],
            ),
            (
                "mask matching no level",
                vec![full_image(), gdal_mask(40, 40, 4, 1)],
            ),
            (
                "mask of four bits",
                vec![full_image(), gdal_mask(64, 64, 4, 4)],
            ),
        ];
        for (case, ifds) in refused {
            let err = open_err(&build_gdal_shaped_tiff(&ifds, PIXEL_IS_AREA));
            assert!(err.contains("mask"), "{case}: {err}");
        }
    }

    #[test]
    fn a_later_page_without_the_reduced_image_bit_is_not_an_overview() {
        let full = byte_image_entries((32, 32), 16, 1, 1, 1);
        let mut overview = byte_image_entries((16, 16), 16, 1, 1, 1);
        overview.push(longs(254, &[1]));
        let same_format_page = byte_image_entries((16, 16), 16, 1, 1, 1);
        let mut signed_page = byte_image_entries((8, 8), 16, 1, 1, 1);
        replace_entry(&mut signed_page, shorts(339, &[2]));
        // tiff NewSubfileType 2 is FILETYPE_PAGE
        signed_page.push(longs(254, &[2]));
        let image = |entries: Vec<TiffEntry>, sample: u8, tiles: usize| TestIfd {
            entries,
            blocks: vec![vec![sample; 256]; tiles],
            striped: false,
        };
        let tiff = assemble_tiff(&[
            image(full, 10, 4),
            image(same_format_page, 99, 1),
            image(overview, 20, 1),
            image(signed_page, 77, 1),
        ]);
        let reader = CogReader::open(tiff.as_slice()).unwrap();
        let sizes: Vec<_> = reader
            .levels()
            .iter()
            .map(|level| (level.width, level.height))
            .collect();
        assert_eq!(sizes, [(32, 32), (16, 16)]);
        assert_eq!(reader.read_window(0, 0, 0, 2, 2).unwrap(), [10.0; 4]);
        assert_eq!(reader.read_window(1, 0, 0, 2, 2).unwrap(), [20.0; 4]);
    }

    const MASKED_COG_GHOST_AREA: &[u8] = b"GDAL_STRUCTURAL_METADATA_SIZE=000174 bytes\n\
        LAYOUT=IFDS_BEFORE_DATA\nBLOCK_ORDER=ROW_MAJOR\nBLOCK_LEADER=SIZE_AS_UINT4\n\
        BLOCK_TRAILER=LAST_4_BYTES_REPEATED\nKNOWN_INCOMPATIBLE_EDITION=NO\n\
        MASK_INTERLEAVED_WITH_IMAGERY=YES\n";

    struct MaskedCogLevel {
        width: u32,
        height: u32,
        side: u32,
        samples: u32,
        format: SampleFormat,
        nodata: Option<&'static str>,
        mask_bits: u32,
        image_tiles: Vec<Vec<u8>>,
        mask_tiles: Vec<Vec<u8>>,
    }

    struct MaskedCogIfd<'a> {
        width: u32,
        height: u32,
        side: u32,
        new_subfile_type: u32,
        samples: u32,
        bits: u32,
        sample_format: u32,
        nodata: Option<&'a str>,
        tiles: &'a [Vec<u8>],
    }

    impl MaskedCogLevel {
        fn image_ifd(&self, overview: bool) -> MaskedCogIfd<'_> {
            MaskedCogIfd {
                width: self.width,
                height: self.height,
                side: self.side,
                new_subfile_type: u32::from(overview),
                samples: self.samples,
                bits: u32::from(self.format.bits()),
                sample_format: u32::from(self.format.tag_value()),
                nodata: self.nodata,
                tiles: &self.image_tiles,
            }
        }

        fn mask_ifd(&self, overview: bool) -> MaskedCogIfd<'_> {
            MaskedCogIfd {
                width: self.width,
                height: self.height,
                side: self.side,
                new_subfile_type: 4 | u32::from(overview),
                samples: 1,
                bits: self.mask_bits,
                sample_format: 1,
                nodata: None,
                tiles: &self.mask_tiles,
            }
        }
    }

    impl MaskedCogIfd<'_> {
        fn entries(&self, first: bool) -> u32 {
            13 + u32::from(self.new_subfile_type != 0)
                + if first { 3 } else { 0 }
                + u32::from(self.nodata.is_some())
        }

        fn byte_count_bytes(&self) -> u32 {
            let tile_bytes = (self.side * self.bits * self.samples).div_ceil(8) * self.side;
            // libtiff _WriteAsType allows SHORT counts for deflate tiles under this size
            if self.tiles.len() > 1 && tile_bytes < 0xFFFF / 10 {
                2
            } else {
                4
            }
        }

        fn offset_array_bytes(&self) -> u32 {
            if self.tiles.len() > 1 {
                self.tiles.len() as u32 * 4
            } else {
                0
            }
        }

        fn count_array_bytes(&self) -> u32 {
            let bytes = self.tiles.len() as u32 * self.byte_count_bytes();
            if bytes > 4 { bytes } else { 0 }
        }
    }

    fn build_masked_cog(levels: &[MaskedCogLevel]) -> Vec<u8> {
        let (full, overviews) = levels.split_first().unwrap();
        let mut ifds = vec![full.image_ifd(false), full.mask_ifd(false)];
        ifds.extend(overviews.iter().map(|level| level.image_ifd(true)));
        ifds.extend(overviews.iter().map(|level| level.mask_ifd(true)));
        let image_at = |level: usize| if level == 0 { 0 } else { level + 1 };
        let mask_at = |level: usize| if level == 0 { 1 } else { level + levels.len() };

        let stored: Vec<Vec<Vec<u8>>> = ifds
            .iter()
            .map(|ifd| {
                ifd.tiles
                    .iter()
                    .map(|tile| {
                        if tile.is_empty() {
                            Vec::new()
                        } else {
                            zlib(tile)
                        }
                    })
                    .collect()
            })
            .collect();

        let first_directory = 8 + MASKED_COG_GHOST_AREA.len() as u32;
        let mut at = first_directory;
        let mut directory_starts = Vec::new();
        for (index, ifd) in ifds.iter().enumerate() {
            directory_starts.push(at);
            let geo_bytes = if index == 0 { GEO_BYTES as u32 } else { 0 };
            at += 2 + ifd.entries(index == 0) * 12 + 4 + geo_bytes;
        }
        let mut array_starts = Vec::new();
        for ifd in &ifds {
            array_starts.push(at);
            at += ifd.offset_array_bytes() + ifd.count_array_bytes();
        }

        let mut tile_offsets: Vec<Vec<u32>> = vec![Vec::new(); ifds.len()];
        let mut tile_data = Vec::new();
        for level in (0..levels.len()).rev() {
            let (image_tiles, mask_tiles) = (&stored[image_at(level)], &stored[mask_at(level)]);
            assert_eq!(image_tiles.len(), mask_tiles.len());
            for (image_tile, mask_tile) in image_tiles.iter().zip(mask_tiles) {
                for (ifd_index, payload) in
                    [(image_at(level), image_tile), (mask_at(level), mask_tile)]
                {
                    if payload.is_empty() {
                        tile_offsets[ifd_index].push(0);
                        continue;
                    }
                    push_u32(&mut tile_data, payload.len() as u32);
                    tile_offsets[ifd_index].push(at + tile_data.len() as u32);
                    tile_data.extend_from_slice(payload);
                    tile_data.extend_from_slice(&payload[payload.len() - 4..]);
                }
            }
        }

        let mut buf = Vec::new();
        buf.extend_from_slice(b"II");
        push_u16(&mut buf, 42);
        push_u32(&mut buf, first_directory);
        buf.extend_from_slice(MASKED_COG_GHOST_AREA);
        for (index, ifd) in ifds.iter().enumerate() {
            let first = index == 0;
            let entries = ifd.entries(first);
            let tile_count = ifd.tiles.len() as u32;
            let per_sample = |value: u32| {
                if ifd.samples == 2 {
                    value | (value << 16)
                } else {
                    value
                }
            };
            let offsets_value = if tile_count == 1 {
                tile_offsets[index][0]
            } else {
                array_starts[index]
            };
            let counts_value = if ifd.count_array_bytes() > 0 {
                array_starts[index] + ifd.offset_array_bytes()
            } else {
                stored[index]
                    .iter()
                    .rev()
                    .fold(0u32, |value, tile| (value << 16) | tile.len() as u32)
            };
            let count_type = if ifd.byte_count_bytes() == 2 { 3 } else { 4 };
            let is_mask = ifd.new_subfile_type & 4 != 0;

            push_u16(&mut buf, entries as u16);
            if ifd.new_subfile_type != 0 {
                push_entry(&mut buf, 254, 4, 1, ifd.new_subfile_type);
            }
            push_entry(&mut buf, 256, 3, 1, ifd.width);
            push_entry(&mut buf, 257, 3, 1, ifd.height);
            push_entry(&mut buf, 258, 3, ifd.samples, per_sample(ifd.bits));
            push_entry(&mut buf, 259, 3, 1, 8);
            push_entry(&mut buf, 262, 3, 1, if is_mask { 4 } else { 1 });
            push_entry(&mut buf, 277, 3, 1, ifd.samples);
            push_entry(&mut buf, 284, 3, 1, 1);
            push_entry(&mut buf, 317, 3, 1, 1);
            push_entry(&mut buf, 322, 3, 1, ifd.side);
            push_entry(&mut buf, 323, 3, 1, ifd.side);
            push_entry(&mut buf, 324, 4, tile_count, offsets_value);
            push_entry(&mut buf, 325, count_type, tile_count, counts_value);
            push_entry(&mut buf, 339, 3, ifd.samples, per_sample(ifd.sample_format));
            let aux = directory_starts[index] + 2 + entries * 12 + 4;
            if first {
                push_entry(&mut buf, 33550, 12, 3, aux);
                push_entry(&mut buf, 33922, 12, 6, aux + 24);
                push_entry(&mut buf, 34735, 3, GEO_KEY_SHORTS as u32, aux + 72);
            }
            if let Some(text) = ifd.nodata {
                assert!(
                    text.len() < INLINE_BYTES,
                    "only inline nodata text is built"
                );
                let mut inline = [0u8; INLINE_BYTES];
                inline[..text.len()].copy_from_slice(text.as_bytes());
                push_entry(
                    &mut buf,
                    42113,
                    2,
                    text.len() as u32 + 1,
                    u32::from_le_bytes(inline),
                );
            }
            push_u32(
                &mut buf,
                directory_starts.get(index + 1).copied().unwrap_or(0),
            );
            if first {
                for v in [GDAL_SHAPED_SCALE.0, GDAL_SHAPED_SCALE.1, 0.0] {
                    buf.extend_from_slice(&v.to_le_bytes());
                }
                let (x, y) = GDAL_SHAPED_ORIGIN;
                for v in [0.0, 0.0, 0.0, x, y, 0.0] {
                    buf.extend_from_slice(&v.to_le_bytes());
                }
                for v in [
                    1,
                    1,
                    0,
                    3,
                    1024,
                    0,
                    1,
                    2,
                    1025,
                    0,
                    1,
                    PIXEL_IS_AREA,
                    2048,
                    0,
                    1,
                    4326,
                ] {
                    push_u16(&mut buf, v);
                }
            }
        }
        for (index, ifd) in ifds.iter().enumerate() {
            if ifd.offset_array_bytes() > 0 {
                for &offset in &tile_offsets[index] {
                    push_u32(&mut buf, offset);
                }
            }
            if ifd.count_array_bytes() > 0 {
                for tile in &stored[index] {
                    if ifd.byte_count_bytes() == 2 {
                        push_u16(&mut buf, tile.len() as u16);
                    } else {
                        push_u32(&mut buf, tile.len() as u32);
                    }
                }
            }
        }
        buf.extend_from_slice(&tile_data);
        buf
    }

    fn masked_cog_value(col: u32, row: u32, sample: u32) -> u8 {
        ((col + 3 * row + 50 * sample) % 100 + 1) as u8
    }

    fn masked_cog_level(
        (width, height): (u32, u32),
        samples: u32,
        mask_bits: u32,
        format: SampleFormat,
        opaque: impl Fn(u32, u32) -> bool,
    ) -> MaskedCogLevel {
        let side = 32;
        let row_bytes = (side * mask_bits).div_ceil(8) as usize;
        let mut image_tiles = Vec::new();
        let mut mask_tiles = Vec::new();
        for tile_row in 0..height.div_ceil(side) {
            for tile_col in 0..width.div_ceil(side) {
                let mut image_tile = Vec::new();
                let mut mask_tile = vec![0u8; row_bytes * side as usize];
                for y in 0..side {
                    for x in 0..side {
                        let (col, row) = (tile_col * side + x, tile_row * side + y);
                        for sample in 0..samples {
                            let value = f64::from(masked_cog_value(col, row, sample));
                            format.encode(value, &mut image_tile).unwrap();
                        }
                        if !opaque(col, row) {
                            continue;
                        }
                        let row_start = y as usize * row_bytes;
                        if mask_bits == 1 {
                            mask_tile[row_start + x as usize / 8] |= 0x80u8 >> (x % 8);
                        } else {
                            mask_tile[row_start + x as usize] = 255;
                        }
                    }
                }
                image_tiles.push(image_tile);
                mask_tiles.push(mask_tile);
            }
        }
        MaskedCogLevel {
            width,
            height,
            side,
            samples,
            format,
            nodata: None,
            mask_bits,
            image_tiles,
            mask_tiles,
        }
    }

    fn assert_masked_window<R: RangeRead>(
        reader: &CogReader<R>,
        level: usize,
        (col0, row0, cols, rows): (usize, usize, usize, usize),
        opaque: impl Fn(u32, u32) -> bool,
    ) {
        let window = reader
            .read_window_bands(level, col0, row0, cols, rows)
            .unwrap();
        for (band, data) in window.iter().enumerate() {
            for row in 0..rows {
                for col in 0..cols {
                    let (x, y) = ((col0 + col) as u32, (row0 + row) as u32);
                    let got = data[row * cols + col];
                    if opaque(x, y) {
                        let want = f64::from(masked_cog_value(x, y, band as u32));
                        assert_eq!(got, want, "level {level} band {band} at {x},{y}");
                    } else {
                        assert!(got.is_nan(), "level {level} band {band} at {x},{y}: {got}");
                    }
                }
            }
        }
    }

    #[test]
    fn gdal_cog_layout_masks_every_band_of_every_level() {
        let full_opaque = |col: u32, row: u32| !(col + row).is_multiple_of(3);
        let first_overview_opaque = |col: u32, _row: u32| col.is_multiple_of(2);
        let second_overview_opaque = |_col: u32, row: u32| !row.is_multiple_of(5);
        for mask_bits in [1, 8] {
            let tiff = build_masked_cog(&[
                masked_cog_level((96, 64), 2, mask_bits, SampleFormat::U8, full_opaque),
                masked_cog_level(
                    (48, 32),
                    2,
                    mask_bits,
                    SampleFormat::U8,
                    first_overview_opaque,
                ),
                masked_cog_level(
                    (24, 16),
                    2,
                    mask_bits,
                    SampleFormat::U8,
                    second_overview_opaque,
                ),
            ]);
            let chain = ifd_chain(&tiff);
            let subfile_types: Vec<Option<u32>> = chain.iter().map(|ifd| ifd.value(254)).collect();
            assert_eq!(
                subfile_types,
                vec![None, Some(4), Some(1), Some(1), Some(5), Some(5)]
            );

            let reader = CogReader::open(tiff.as_slice()).unwrap();
            let widths: Vec<f64> = reader.levels().iter().map(|l| l.pixel_width).collect();
            assert_eq!(widths, vec![0.5, 1.0, 2.0]);
            assert_masked_window(&reader, 0, (0, 0, 96, 64), full_opaque);
            assert_masked_window(&reader, 0, (28, 28, 8, 8), full_opaque);
            assert_masked_window(&reader, 1, (0, 0, 48, 32), first_overview_opaque);
            assert_masked_window(&reader, 2, (0, 0, 24, 16), second_overview_opaque);
        }
    }

    #[test]
    fn small_tile_byte_counts_stored_as_short_address_the_right_tiles() {
        let tiff = build_masked_cog(&[
            masked_cog_level((96, 64), 1, 1, SampleFormat::U8, |col, _row| col < 40),
            masked_cog_level((48, 32), 1, 1, SampleFormat::U8, |_col, row| row < 10),
        ]);
        let chain = ifd_chain(&tiff);
        let count_types: Vec<u16> = chain.iter().map(|ifd| ifd.entry(325).unwrap().0).collect();
        assert_eq!(count_types, vec![3, 3, 3, 3]);

        let reader = CogReader::open(tiff.as_slice()).unwrap();
        assert_masked_window(&reader, 0, (0, 0, 96, 64), |col, _row| col < 40);
        assert_masked_window(&reader, 1, (0, 0, 48, 32), |_col, row| row < 10);
    }

    #[test]
    fn a_masked_window_fetches_only_the_image_and_mask_tiles_it_touches() {
        let tiff = build_masked_cog(&[masked_cog_level(
            (96, 64),
            1,
            1,
            SampleFormat::U8,
            |col, _row| col < 40,
        )]);
        let reader = CogReader::open(RecordingReader {
            data: tiff.as_slice(),
            fetched: Cell::new(0),
        })
        .unwrap();
        let level = &reader.levels()[0];
        let Some(LevelMask::Internal(mask)) = &level.mask else {
            panic!("level 0 has no internal mask");
        };
        let tile_bytes = (level.tile_byte_counts[4] + mask.tile_byte_counts[4]) as usize;

        let before = reader.files[0].fetched.get();
        assert_masked_window(&reader, 0, (33, 33, 4, 4), |col, _row| col < 40);
        assert_eq!(reader.files[0].fetched.get() - before, tile_bytes);
    }

    struct NoEmptyRanges<'a>(&'a [u8]);

    impl RangeRead for NoEmptyRanges<'_> {
        fn read_range(&self, offset: u64, len: u64) -> Result<Vec<u8>, Error> {
            assert_ne!(len, 0, "empty range at {offset}");
            self.0.read_range(offset, len)
        }
    }

    #[test]
    fn a_sparse_mask_tile_masks_its_pixels_without_a_fetch() {
        let mut level = masked_cog_level((96, 64), 1, 1, SampleFormat::U8, |_col, _row| true);
        level.image_tiles[1] = Vec::new();
        level.mask_tiles[1] = Vec::new();
        let tiff = build_masked_cog(&[level]);
        let reader = CogReader::open(NoEmptyRanges(tiff.as_slice())).unwrap();

        let outside_sparse_tile = |col: u32, row: u32| !((32..64).contains(&col) && row < 32);
        assert_masked_window(&reader, 0, (0, 0, 96, 64), outside_sparse_tile);
        assert_masked_window(&reader, 0, (32, 0, 32, 32), outside_sparse_tile);
    }

    #[test]
    fn a_sparse_image_tile_under_a_stored_mask_reads_as_zero_where_opaque() {
        let opaque = |col: u32, _row: u32| col.is_multiple_of(2);
        let mut level = masked_cog_level((96, 64), 1, 1, SampleFormat::U8, opaque);
        level.image_tiles[1] = Vec::new();
        let tiff = build_masked_cog(&[level]);
        let reader = CogReader::open(NoEmptyRanges(tiff.as_slice())).unwrap();
        let window = reader.read_window(0, 0, 0, 96, 64).unwrap();
        for (index, &got) in window.iter().enumerate() {
            let (row, col) = ((index / 96) as u32, (index % 96) as u32);
            if !opaque(col, row) {
                assert!(got.is_nan(), "{col},{row}: {got}");
            } else if (32..64).contains(&col) && row < 32 {
                assert_eq!(got, 0.0, "{col},{row}");
            } else {
                assert_eq!(got, f64::from(masked_cog_value(col, row, 0)), "{col},{row}");
            }
        }
    }

    #[test]
    fn an_unmasked_sparse_tile_reads_as_nodata_or_zero_without_a_fetch() {
        let window_of = |bits: u32, format: u32, nodata: Option<&str>| -> Vec<f64> {
            let tiff = build_test_tiff(16, 16, bits, format, 8, 1, nodata, &[]);
            let reader = CogReader::open(NoEmptyRanges(tiff.as_slice())).unwrap();
            reader.read_window(0, 0, 0, 16, 16).unwrap()
        };
        assert_eq!(window_of(8, 1, None), vec![0.0; 256]);
        assert_eq!(window_of(32, 3, None), vec![0.0; 256]);
        for (bits, format, nodata) in [(8, 1, "255"), (32, 3, "-9999"), (32, 3, "nan")] {
            let window = window_of(bits, format, Some(nodata));
            assert!(window.iter().all(|value| value.is_nan()), "{nodata}");
        }
    }

    fn set_tiepoint_raster_position(tiff: &mut [u8], raster_i: f64, raster_j: f64) {
        let tiepoint_at = ifd_chain(tiff)[0].value(33922).unwrap() as usize;
        tiff[tiepoint_at..tiepoint_at + 8].copy_from_slice(&raster_i.to_le_bytes());
        tiff[tiepoint_at + 8..tiepoint_at + 16].copy_from_slice(&raster_j.to_le_bytes());
    }

    #[test]
    fn tiepoint_raster_position_moves_the_cog_origin_to_the_first_pixel() {
        let images = [gdal_image(64, 64, 0, 10)];

        let mut area = build_gdal_shaped_tiff(&images, PIXEL_IS_AREA);
        set_tiepoint_raster_position(&mut area, 10.0, 4.0);
        let reader = CogReader::open(area.as_slice()).unwrap();
        assert_eq!(reader.meta().unwrap().origin_x, 2.0);
        assert_eq!(reader.meta().unwrap().origin_y, 48.0);

        let mut point = build_gdal_shaped_tiff(&images, PIXEL_IS_POINT);
        set_tiepoint_raster_position(&mut point, 10.0, 4.0);
        let reader = CogReader::open(point.as_slice()).unwrap();
        assert_eq!(reader.meta().unwrap().origin_x, 1.75);
        assert_eq!(reader.meta().unwrap().origin_y, 48.125);
    }

    #[test]
    fn pixel_is_point_moves_the_cog_origin_and_pixel_is_area_does_not() {
        let images = [gdal_image(64, 64, 0, 10), gdal_image(32, 32, 1, 20)];

        let point = build_gdal_shaped_tiff(&images, PIXEL_IS_POINT);
        let reader = CogReader::open(point.as_slice()).unwrap();
        assert_eq!(reader.meta().unwrap().origin_x, 6.75);
        assert_eq!(reader.meta().unwrap().origin_y, 47.125);
        assert_eq!(reader.meta().unwrap().pixel_width, 0.5);
        assert_eq!(reader.meta().unwrap().pixel_height, 0.25);
        assert_eq!(reader.meta().unwrap().geo_keys.epsg(), Some(4326));

        let area = build_gdal_shaped_tiff(&images, PIXEL_IS_AREA);
        let reader = CogReader::open(area.as_slice()).unwrap();
        assert_eq!(reader.meta().unwrap().origin_x, 7.0);
        assert_eq!(reader.meta().unwrap().origin_y, 47.0);
    }

    #[test]
    fn a_tiepoint_without_a_pixel_scale_opens_and_has_no_pixel_grid() {
        let mut tiff = build_gdal_shaped_tiff(&[gdal_image(64, 64, 0, 10)], PIXEL_IS_AREA);
        let chain = ifd_chain(&tiff);
        let entry = chain[0].offset as usize + 2;
        let scale_entry = (0..chain[0].entries.len())
            .map(|i| entry + i * 12)
            .find(|&at| u16_at(&tiff, at) == 33550)
            .unwrap();
        tiff[scale_entry..scale_entry + 2].copy_from_slice(&33551u16.to_le_bytes());
        let reader = CogReader::open(tiff.as_slice()).unwrap();
        assert!(
            matches!(reader.georeferencing(), Georeferencing::Tiepoints(points) if points.len() == 1)
        );
        let err = reader.meta().unwrap_err().to_string();
        assert!(err.contains("1 ground control points"), "{err}");
    }

    fn splitmix(seed: u64, index: usize) -> [u8; 8] {
        let mut z = ((seed << 32) ^ index as u64).wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)).to_le_bytes()
    }

    fn integer_band<T: Sample>(
        count: usize,
        seed: u64,
        nodata: Option<Nodata>,
        band: impl Fn(Vec<T>, Option<T::Nodata>) -> TypedSamples,
    ) -> TypedSamples {
        let nodata = sample_nodata::<T>(nodata).unwrap();
        let values = (0..count)
            .map(|index| match nodata {
                Some(sentinel) if index % 7 == 3 => T::of_nodata(sentinel),
                _ => {
                    let halves = [splitmix(seed, index), splitmix(seed + 1000, index)];
                    T::from_le_slice(&halves.concat())
                }
            })
            .collect();
        band(values, nodata)
    }

    fn float_values<T: F64Sample>(count: usize, seed: u64, absent: T) -> Vec<T> {
        (0..count)
            .map(|index| {
                let value = T::from_le_slice(&splitmix(seed, index));
                if index % 7 == 3 {
                    absent
                } else if value.to_f64().is_finite() {
                    value
                } else {
                    T::from_f64(0.5)
                }
            })
            .collect()
    }

    fn pattern_band(
        format: SampleFormat,
        (width, height): (usize, usize),
        seed: u64,
        nodata: Option<Nodata>,
    ) -> TypedSamples {
        let count = width * height;
        match format {
            SampleFormat::U8 => integer_band(count, seed, nodata, |values, nodata| {
                TypedSamples::U8 { values, nodata }
            }),
            SampleFormat::I8 => integer_band(count, seed, nodata, |values, nodata| {
                TypedSamples::I8 { values, nodata }
            }),
            SampleFormat::U16 => integer_band(count, seed, nodata, |values, nodata| {
                TypedSamples::U16 { values, nodata }
            }),
            SampleFormat::I16 => integer_band(count, seed, nodata, |values, nodata| {
                TypedSamples::I16 { values, nodata }
            }),
            SampleFormat::U32 => integer_band(count, seed, nodata, |values, nodata| {
                TypedSamples::U32 { values, nodata }
            }),
            SampleFormat::I32 => integer_band(count, seed, nodata, |values, nodata| {
                TypedSamples::I32 { values, nodata }
            }),
            SampleFormat::F32 => {
                let absent = sample_nodata::<f32>(nodata).unwrap().unwrap_or(f32::NAN);
                TypedSamples::F32(float_values(count, seed, absent))
            }
            SampleFormat::F64 => {
                let absent = sample_nodata::<f64>(nodata).unwrap().unwrap_or(f64::NAN);
                TypedSamples::F64(float_values(count, seed, absent))
            }
            SampleFormat::I64 => integer_band(count, seed, nodata, |values, nodata| {
                TypedSamples::I64 { values, nodata }
            }),
            SampleFormat::U64 => integer_band(count, seed, nodata, |values, nodata| {
                TypedSamples::U64 { values, nodata }
            }),
            SampleFormat::CI16 => integer_band(count, seed, nodata, |values, nodata| {
                TypedSamples::CI16 { values, nodata }
            }),
            SampleFormat::CI32 => integer_band(count, seed, nodata, |values, nodata| {
                TypedSamples::CI32 { values, nodata }
            }),
            SampleFormat::CF32 => integer_band(count, seed, nodata, |values, nodata| {
                TypedSamples::CF32 { values, nodata }
            }),
            SampleFormat::CF64 => integer_band(count, seed, nodata, |values, nodata| {
                TypedSamples::CF64 { values, nodata }
            }),
        }
    }

    fn declared_nodata(format: SampleFormat, declared: bool) -> Option<Nodata> {
        declared.then(|| match format.integer_range() {
            Some(range) => Nodata::parse(format, &range.end().to_string()).unwrap(),
            None => Nodata::F64(-9999.0),
        })
    }

    fn stored_bytes(band: &TypedSamples, format: SampleFormat) -> Vec<u8> {
        fn le_bytes<T: Sample>(values: &[T]) -> Vec<u8> {
            let mut bytes = Vec::new();
            for value in values {
                value.push_le(&mut bytes);
            }
            bytes
        }
        match band {
            TypedSamples::I64 { values, .. } => le_bytes(values),
            TypedSamples::U64 { values, .. } => le_bytes(values),
            TypedSamples::CI16 { values, .. } => le_bytes(values),
            TypedSamples::CI32 { values, .. } => le_bytes(values),
            TypedSamples::CF32 { values, .. } => le_bytes(values),
            TypedSamples::CF64 { values, .. } => le_bytes(values),
            fits_f64 => {
                let mut bytes = Vec::new();
                for value in fits_f64.widened().unwrap() {
                    format.encode(value, &mut bytes).unwrap();
                }
                bytes
            }
        }
    }

    fn assert_same_samples(got: &TypedSamples, want: &TypedSamples, what: &str) {
        let float = matches!(
            (got, want),
            (TypedSamples::F32(_), TypedSamples::F32(_))
                | (TypedSamples::F64(_), TypedSamples::F64(_))
        );
        if want.format().is_complex() {
            assert_eq!(got.format(), want.format(), "{what}");
            // random complex float samples include NaN, which is unequal to itself
            let same = stored_bytes(got, got.format()) == stored_bytes(want, want.format());
            assert!(same, "{what}");
            return;
        }
        if !float {
            assert_eq!(got, want, "{what}");
            return;
        }
        let (got, want) = (got.widened().unwrap(), want.widened().unwrap());
        assert_eq!(got.len(), want.len(), "{what}: size");
        for (index, (&got, &want)) in got.iter().zip(&want).enumerate() {
            assert!(
                same_value(got, want),
                "{what}: sample {index} is {got}, expected {want}"
            );
        }
    }

    fn zstd(bytes: &[u8]) -> Vec<u8> {
        ruzstd::encoding::compress_to_vec(bytes, ruzstd::encoding::CompressionLevel::Fastest)
    }

    fn lzw(bytes: &[u8]) -> Vec<u8> {
        weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
            .encode(bytes)
            .unwrap()
    }

    fn with_predictor(
        raw: &[u8],
        predictor: u16,
        width: usize,
        samples_per_pixel: usize,
        sample_bytes: usize,
    ) -> Vec<u8> {
        if predictor == 1 {
            return raw.to_vec();
        }
        let values_per_row = width * samples_per_pixel;
        let row_bytes = values_per_row * sample_bytes;
        let mut out = Vec::with_capacity(raw.len());
        for row in raw.chunks_exact(row_bytes) {
            if predictor == 2 {
                let samples: Vec<u64> = row
                    .chunks_exact(sample_bytes)
                    .map(|bytes| {
                        let mut wide = [0u8; 8];
                        wide[..sample_bytes].copy_from_slice(bytes);
                        u64::from_le_bytes(wide)
                    })
                    .collect();
                for (index, &sample) in samples.iter().enumerate() {
                    let difference = if index < samples_per_pixel {
                        sample
                    } else {
                        sample.wrapping_sub(samples[index - samples_per_pixel])
                    };
                    out.extend_from_slice(&difference.to_le_bytes()[..sample_bytes]);
                }
            } else {
                // byte planes, most significant first, then forward differencing one pixel back
                let mut planes = vec![0u8; row_bytes];
                for (index, sample) in row.chunks_exact(sample_bytes).enumerate() {
                    for plane in 0..sample_bytes {
                        planes[plane * values_per_row + index] = sample[sample_bytes - 1 - plane];
                    }
                }
                for index in (samples_per_pixel..row_bytes).rev() {
                    planes[index] = planes[index].wrapping_sub(planes[index - samples_per_pixel]);
                }
                out.extend_from_slice(&planes);
            }
        }
        out
    }

    #[test]
    fn every_format_reads_typed_through_lzw_deflate_and_zstd_with_each_predictor_it_takes() {
        let side = 16usize;
        let predictor_cases = SampleFormat::ALL.into_iter().flat_map(|format| {
            // tiff predictor 2 differences whole samples of any format, predictor 3 differences float bytes
            let predictors: &[u16] = match format {
                SampleFormat::F32 | SampleFormat::F64 => &[2, 3],
                // libtiff PredictorSetup refuses 128 bit samples
                SampleFormat::CF64 => &[1],
                _ => &[2],
            };
            predictors.iter().map(move |&predictor| (format, predictor))
        });
        for (format, predictor) in predictor_cases {
            for declared in [false, true] {
                let declared_value = declared_nodata(format, declared);
                let band = pattern_band(format, (side, side), 11, declared_value);
                let raw = stored_bytes(&band, format);
                let predicted = with_predictor(&raw, predictor, side, 1, format.bytes() as usize);
                let nodata = declared_value.map(|value| value.to_string());
                for (compression, stored) in [
                    (5u16, lzw(&predicted)),
                    (8u16, zlib(&predicted)),
                    (50000u16, zstd(&predicted)),
                ] {
                    let tiff = build_test_tiff(
                        side as u32,
                        side as u32,
                        u32::from(format.bits()),
                        u32::from(format.tag_value()),
                        compression,
                        predictor,
                        nodata.as_deref(),
                        &stored,
                    );
                    let reader = CogReader::open(tiff.as_slice()).unwrap();
                    let read = reader.read_window_typed(0, 0, 0, side, side).unwrap();
                    assert_same_samples(
                        &read[0],
                        &band,
                        &format!(
                            "{} compression {compression} predictor {predictor} nodata {declared}",
                            format.name()
                        ),
                    );
                }
            }
        }
    }

    #[test]
    fn horizontal_differencing_of_pixel_interleaved_float_bands_reads_each_band() {
        let (side, bands) = (16usize, 2usize);
        let f32_values: Vec<f32> = (0..side * side * bands)
            .map(|i| (i as f32 * 0.37).sin() * 0.5 + (i % bands) as f32)
            .collect();
        let f64_values: Vec<f64> = f32_values.iter().map(|&v| f64::from(v) / 3.0).collect();
        let f32_raw: Vec<u8> = f32_values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let f64_raw: Vec<u8> = f64_values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let wide_f32: Vec<f64> = f32_values.iter().map(|&v| f64::from(v)).collect();
        for (bits, raw, want) in [(32u16, f32_raw, wide_f32), (64, f64_raw, f64_values)] {
            let tile = with_predictor(&raw, 2, side, bands, usize::from(bits / 8));
            let tiff = build_banded_tiff(16, 16, &[bits; 2], &[3; 2], 1, 2, &[tile]);
            let reader = CogReader::open(tiff.as_slice()).unwrap();
            let got = reader.read_window_bands(0, 0, 0, side, side).unwrap();
            for (band, got_band) in got.iter().enumerate() {
                let band_want: Vec<f64> = want.iter().skip(band).step_by(bands).copied().collect();
                assert_eq!(*got_band, band_want, "{bits} bit band {band}");
            }
        }
    }

    fn build_striped_u16_tiff(
        width: u32,
        height: u32,
        rows_per_strip: Option<u32>,
        compression: u16,
        predictor: u16,
        strips: &[Vec<u8>],
    ) -> Vec<u8> {
        let n: u32 = if rows_per_strip.is_some() { 14 } else { 13 };
        let aux = 8 + 2 + n * 12 + 4;
        let (scale_off, tp_off, gk_off, arrays_off) = (aux, aux + 24, aux + 72, aux + 88);
        let strip_count = strips.len() as u32;
        let mut data_off = if strip_count == 1 {
            arrays_off
        } else {
            arrays_off + strip_count * 8
        };
        let mut offsets = Vec::new();
        for strip in strips {
            offsets.push(data_off);
            data_off += strip.len() as u32;
        }
        let byte_counts: Vec<u32> = strips.iter().map(|strip| strip.len() as u32).collect();
        let (offsets_value, counts_value) = if strip_count == 1 {
            (offsets[0], byte_counts[0])
        } else {
            (arrays_off, arrays_off + strip_count * 4)
        };

        let mut buf = Vec::new();
        buf.extend_from_slice(b"II");
        push_u16(&mut buf, 42);
        push_u32(&mut buf, 8);
        push_u16(&mut buf, n as u16);
        push_entry(&mut buf, 256, 3, 1, width);
        push_entry(&mut buf, 257, 3, 1, height);
        push_entry(&mut buf, 258, 3, 1, 16);
        push_entry(&mut buf, 259, 3, 1, u32::from(compression));
        push_entry(&mut buf, 262, 3, 1, 1);
        push_entry(&mut buf, 273, 4, strip_count, offsets_value);
        push_entry(&mut buf, 277, 3, 1, 1);
        if let Some(rows) = rows_per_strip {
            push_entry(&mut buf, 278, 4, 1, rows);
        }
        push_entry(&mut buf, 279, 4, strip_count, counts_value);
        push_entry(&mut buf, 317, 3, 1, u32::from(predictor));
        push_entry(&mut buf, 339, 3, 1, 1);
        push_entry(&mut buf, 33550, 12, 3, scale_off);
        push_entry(&mut buf, 33922, 12, 6, tp_off);
        push_entry(&mut buf, 34735, 3, 8, gk_off);
        push_u32(&mut buf, 0);

        for v in [1.0f64, 1.0, 0.0] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for v in [0.0f64, 0.0, 0.0, 5.0, 55.0, 0.0] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for v in [1u16, 1, 0, 1, 2048, 0, 1, 4326] {
            push_u16(&mut buf, v);
        }
        if strip_count > 1 {
            for value in offsets.iter().chain(&byte_counts) {
                push_u32(&mut buf, *value);
            }
        }
        for strip in strips {
            buf.extend_from_slice(strip);
        }
        buf
    }

    fn u16_image(width: usize, height: usize) -> Vec<u16> {
        (0..width * height)
            .map(|i| 1000 + (i * 37 % 211) as u16)
            .collect()
    }

    fn stored_strip(values: &[u16], width: usize, compression: u16, predictor: u16) -> Vec<u8> {
        let raw: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let predicted = if predictor == 2 {
            with_predictor(&raw, 2, width, 1, 2)
        } else {
            raw
        };
        match compression {
            1 => predicted,
            5 => lzw(&predicted),
            8 => zlib(&predicted),
            _ => zstd(&predicted),
        }
    }

    #[test]
    fn striped_tiffs_read_every_strip_including_a_short_last_one() {
        let (width, height, rows_per_strip) = (5usize, 7usize, 3usize);
        let values = u16_image(width, height);
        for (compression, predictor) in [(1u16, 1u16), (5, 2), (8, 2), (50000, 2)] {
            // the last strip holds the one row left after two strips of three
            let strips: Vec<Vec<u8>> = values
                .chunks(rows_per_strip * width)
                .map(|strip| stored_strip(strip, width, compression, predictor))
                .collect();
            assert_eq!(strips.len(), 3);
            let tiff = build_striped_u16_tiff(
                width as u32,
                height as u32,
                Some(rows_per_strip as u32),
                compression,
                predictor,
                &strips,
            );
            let reader = CogReader::open(tiff.as_slice()).unwrap();
            let level = &reader.levels()[0];
            assert_eq!(
                (level.tile_width, level.tile_height),
                (width, rows_per_strip)
            );

            let whole = reader.read_window(0, 0, 0, width, height).unwrap();
            let want: Vec<f64> = values.iter().map(|&v| f64::from(v)).collect();
            assert_eq!(whole, want, "compression {compression}");

            // rows 2 to 6 cross all three strips
            let window = reader.read_window_typed(0, 1, 2, 3, 5).unwrap();
            let TypedSamples::U16 { values: read, .. } = &window[0] else {
                panic!("a 16 bit unsigned tiff reads as U16");
            };
            for row in 0..5 {
                for col in 0..3 {
                    assert_eq!(
                        read[row * 3 + col],
                        values[(row + 2) * width + col + 1],
                        "compression {compression} row {row} col {col}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_striped_tiff_without_rows_per_strip_is_one_strip() {
        let (width, height) = (6usize, 4usize);
        let values = u16_image(width, height);
        let strip = stored_strip(&values, width, 8, 2);
        let tiff = build_striped_u16_tiff(width as u32, height as u32, None, 8, 2, &[strip]);
        let reader = CogReader::open(tiff.as_slice()).unwrap();
        assert_eq!(reader.levels()[0].tile_height, height);
        let got = read_all(&tiff, width, height);
        let want: Vec<f64> = values.iter().map(|&v| f64::from(v)).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn read_geotiff_bands_reads_uncompressed_strips_as_cog_reader_does() {
        let (width, height, rows_per_strip) = (5usize, 7usize, 3usize);
        let values = u16_image(width, height);
        let strips: Vec<Vec<u8>> = values
            .chunks(rows_per_strip * width)
            .map(|strip| stored_strip(strip, width, 1, 1))
            .collect();
        let tiff = build_striped_u16_tiff(
            width as u32,
            height as u32,
            Some(rows_per_strip as u32),
            1,
            1,
            &strips,
        );
        let image = crate::read_geotiff_bands(&tiff).unwrap();
        assert_eq!((image.width, image.height), (width, height));
        assert_eq!(image.bands, vec![read_all(&tiff, width, height)]);
        assert_eq!(image.meta.geo_keys.epsg(), Some(4326));
        assert_eq!((image.meta.origin_x, image.meta.origin_y), (5.0, 55.0));
    }

    fn same_value(got: f64, want: f64) -> bool {
        got == want || (got.is_nan() && want.is_nan())
    }

    fn format_and_nodata(band: &TypedSamples) -> (SampleFormat, Option<f64>) {
        match band {
            TypedSamples::U8 { nodata, .. } => (SampleFormat::U8, nodata.map(f64::from)),
            TypedSamples::I8 { nodata, .. } => (SampleFormat::I8, nodata.map(f64::from)),
            TypedSamples::U16 { nodata, .. } => (SampleFormat::U16, nodata.map(f64::from)),
            TypedSamples::I16 { nodata, .. } => (SampleFormat::I16, nodata.map(f64::from)),
            TypedSamples::U32 { nodata, .. } => (SampleFormat::U32, nodata.map(f64::from)),
            TypedSamples::I32 { nodata, .. } => (SampleFormat::I32, nodata.map(f64::from)),
            TypedSamples::F32(_) => (SampleFormat::F32, None),
            TypedSamples::F64(_) => (SampleFormat::F64, None),
            other => panic!("{} samples do not fit an f64", other.format().name()),
        }
    }

    #[test]
    fn typed_reads_give_masked_pixels_the_sentinel_and_refuse_an_integer_mask_without_one() {
        let opaque = |col: u32, row: u32| !(col + row).is_multiple_of(3);
        for format in SampleFormat::ALL
            .into_iter()
            .filter(|format| format.fits_f64())
        {
            for nodata in [Some("0"), None] {
                let what = format!("{} nodata {nodata:?}", format.name());
                let mut level = masked_cog_level((96, 64), 2, 1, format, opaque);
                level.nodata = nodata;
                let tiff = build_masked_cog(&[level]);
                let reader = CogReader::open(tiff.as_slice()).unwrap();
                let read = reader.read_window_typed(0, 0, 0, 96, 64);
                let integer = format.integer_range().is_some();
                if integer && nodata.is_none() {
                    let err = read.unwrap_err().to_string();
                    assert!(err.contains("mask"), "{what}: {err}");
                    continue;
                }
                let bands = read.unwrap();
                assert_eq!(bands.len(), 2, "{what}");
                let masked = if nodata.is_some() { 0.0 } else { f64::NAN };
                for (band, got) in bands.iter().enumerate() {
                    let sentinel = if integer { Some(0.0) } else { None };
                    assert_eq!(format_and_nodata(got), (format, sentinel), "{what}");
                    let values = got.widened().unwrap();
                    for row in 0..64u32 {
                        for col in 0..96u32 {
                            let index = (row * 96 + col) as usize;
                            let want = if opaque(col, row) {
                                f64::from(masked_cog_value(col, row, band as u32))
                            } else {
                                masked
                            };
                            assert!(
                                same_value(values[index], want),
                                "{what} band {band} {col},{row}: {} for {want}",
                                values[index]
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn masked_reads_give_the_mask_as_validity_beside_every_format() {
        let opaque = |col: u32, row: u32| !(col + row).is_multiple_of(3);
        for format in SampleFormat::ALL
            .into_iter()
            .filter(|format| format.fits_f64())
        {
            let what = format.name();
            let tiff = build_masked_cog(&[masked_cog_level((96, 64), 2, 1, format, opaque)]);
            let reader = CogReader::open(tiff.as_slice()).unwrap();
            assert!(reader.levels()[0].masked(), "{what}");
            // the window runs four pixels past the right edge of the level
            let read = reader.read_window_masked(0, 0, 0, 100, 64).unwrap();
            assert_eq!(read.bands.len(), 2, "{what}");
            for (band, got) in read.bands.iter().enumerate() {
                let values = got.widened().unwrap();
                for row in 0..64u32 {
                    for col in 0..100u32 {
                        let index = (row * 100 + col) as usize;
                        let valid = col < 96 && opaque(col, row);
                        assert_eq!(read.valid[index], valid, "{what} ({col}, {row})");
                        if valid {
                            let want = f64::from(masked_cog_value(col, row, band as u32));
                            assert!(same_value(values[index], want), "{what} band {band}");
                        }
                    }
                }
            }
        }
    }

    // tag, tiff type and little-endian value bytes
    type TiffEntry = (u16, u16, Vec<u8>);

    fn shorts(tag: u16, values: &[u16]) -> TiffEntry {
        (
            tag,
            3,
            values
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect(),
        )
    }

    fn longs(tag: u16, values: &[u32]) -> TiffEntry {
        (
            tag,
            4,
            values
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect(),
        )
    }

    fn doubles(tag: u16, values: &[f64]) -> TiffEntry {
        (
            tag,
            12,
            values
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect(),
        )
    }

    struct TestIfd {
        entries: Vec<TiffEntry>,
        blocks: Vec<Vec<u8>>,
        striped: bool,
    }

    fn directory_bytes(ifd: &TestIfd) -> usize {
        // tiff values over 4 bytes sit outside the entry, here right after the ifd
        let outside: usize = ifd
            .entries
            .iter()
            .map(|entry| entry.2.len())
            .filter(|&length| length > 4)
            .sum();
        let block_arrays = if ifd.blocks.len() > 1 {
            ifd.blocks.len() * 8
        } else {
            0
        };
        2 + (ifd.entries.len() + 2) * 12 + 4 + outside + block_arrays
    }

    fn assemble_tiff(ifds: &[TestIfd]) -> Vec<u8> {
        let mut buf = b"II".to_vec();
        push_u16(&mut buf, 42);
        push_u32(&mut buf, 8);
        let mut block_at = 8 + ifds.iter().map(directory_bytes).sum::<usize>();
        for (index, ifd) in ifds.iter().enumerate() {
            let start = buf.len();
            let mut offsets = Vec::new();
            for block in &ifd.blocks {
                offsets.push(block_at as u32);
                block_at += block.len();
            }
            let counts: Vec<u32> = ifd.blocks.iter().map(|block| block.len() as u32).collect();
            let (offsets_tag, counts_tag) = if ifd.striped { (273, 279) } else { (324, 325) };
            let mut entries = ifd.entries.clone();
            entries.push(longs(offsets_tag, &offsets));
            entries.push(longs(counts_tag, &counts));
            entries.sort_by_key(|entry| entry.0);
            let outside_start = start + 2 + entries.len() * 12 + 4;
            let mut outside = Vec::new();
            push_u16(&mut buf, entries.len() as u16);
            for (tag, kind, value) in &entries {
                let width = match *kind {
                    3 => 2,
                    4 => 4,
                    12 => 8,
                    _ => 1,
                };
                let field = if value.len() <= 4 {
                    let mut inline = [0u8; 4];
                    inline[..value.len()].copy_from_slice(value);
                    u32::from_le_bytes(inline)
                } else {
                    let at = outside_start + outside.len();
                    outside.extend_from_slice(value);
                    at as u32
                };
                push_entry(&mut buf, *tag, *kind, (value.len() / width) as u32, field);
            }
            let next = if index + 1 == ifds.len() {
                0
            } else {
                start + directory_bytes(ifd)
            };
            push_u32(&mut buf, next as u32);
            buf.extend_from_slice(&outside);
        }
        for block in ifds.iter().flat_map(|ifd| &ifd.blocks) {
            buf.extend_from_slice(block);
        }
        buf
    }

    fn byte_image_entries(
        (width, height): (usize, usize),
        tile_side: usize,
        samples: usize,
        compression: u16,
        photometric: u16,
    ) -> Vec<TiffEntry> {
        vec![
            shorts(256, &[width as u16]),
            shorts(257, &[height as u16]),
            shorts(258, &vec![8; samples]),
            shorts(259, &[compression]),
            shorts(262, &[photometric]),
            shorts(277, &[samples as u16]),
            shorts(284, &[1]),
            shorts(317, &[1]),
            shorts(322, &[tile_side as u16]),
            shorts(323, &[tile_side as u16]),
            shorts(339, &vec![1; samples]),
            doubles(33550, &[1.0, 1.0, 0.0]),
            doubles(33922, &[0.0, 0.0, 0.0, 5.0, 55.0, 0.0]),
            shorts(34735, &[1, 1, 0, 1, 2048, 0, 1, 4326]),
        ]
    }

    fn replace_entry(entries: &mut Vec<TiffEntry>, entry: TiffEntry) {
        entries.retain(|existing| existing.0 != entry.0);
        entries.push(entry);
    }

    const CODED_SIZE: (usize, usize) = (30, 20);
    const CODED_SIDE: usize = 16;
    // jpeg at quality 95 with 2x2 chroma subsampling moves the smooth_sample gradients by a few levels
    const JPEG_TOLERANCE: i32 = 10;

    fn smooth_sample(col: usize, row: usize, band: usize) -> u8 {
        let value = match band {
            0 => 40 + 3 * col,
            1 => 200 - 2 * row,
            2 => 100 + col + row,
            _ => 30 + 2 * (col + row),
        };
        value as u8
    }

    fn smooth_samples(col: usize, row: usize, bands: &[usize]) -> Vec<u8> {
        bands
            .iter()
            .map(|&band| smooth_sample(col, row, band))
            .collect()
    }

    fn coded_tiles(pixel_samples: impl Fn(usize, usize) -> Vec<u8>) -> Vec<Vec<u8>> {
        let (width, height) = CODED_SIZE;
        let mut tiles = Vec::new();
        for tile_row in 0..height.div_ceil(CODED_SIDE) {
            for tile_col in 0..width.div_ceil(CODED_SIDE) {
                let mut tile = Vec::new();
                for y in 0..CODED_SIDE {
                    for x in 0..CODED_SIDE {
                        tile.extend(pixel_samples(
                            tile_col * CODED_SIDE + x,
                            tile_row * CODED_SIDE + y,
                        ));
                    }
                }
                tiles.push(tile);
            }
        }
        tiles
    }

    fn assert_bands_near(bands: &[TypedSamples], (width, height): (usize, usize), tolerance: i32) {
        for (band, typed) in bands.iter().enumerate() {
            let TypedSamples::U8 { values, .. } = typed else {
                panic!("an 8 bit unsigned tiff reads as U8");
            };
            for row in 0..height {
                for col in 0..width {
                    let got = i32::from(values[row * width + col]);
                    let want = i32::from(smooth_sample(col, row, band));
                    assert!(
                        (got - want).abs() <= tolerance,
                        "band {band} at {col},{row}: {got} vs {want}"
                    );
                }
            }
        }
    }

    #[derive(Clone, Copy)]
    struct JpegEncoding {
        color: jpeg_encoder::ColorType,
        sampling: jpeg_encoder::SamplingFactor,
        component_ids: Option<[u8; 3]>,
    }

    fn libtiff_jpeg(
        pixels: &[u8],
        (width, height): (usize, usize),
        encoding: JpegEncoding,
    ) -> (Vec<u8>, Vec<u8>) {
        let mut stream = Vec::new();
        let mut encoder = jpeg_encoder::Encoder::new(&mut stream, 95);
        encoder.set_sampling_factor(encoding.sampling);
        encoder
            .encode(pixels, width as u16, height as u16, encoding.color)
            .unwrap();
        let mut tables = vec![0xFF, 0xD8];
        let mut block = vec![0xFF, 0xD8];
        let mut at = 2;
        loop {
            let marker = stream[at + 1];
            let end = at + 2 + usize::from(u16::from_be_bytes([stream[at + 2], stream[at + 3]]));
            let mut segment = stream[at..end].to_vec();
            // jpeg SOF0 lists component ids from byte 10 in steps of 3, SOS from byte 5 in steps of 2
            let id_positions = match marker {
                0xC0 => Some((10, 3)),
                0xDA => Some((5, 2)),
                _ => None,
            };
            if let (Some(ids), Some((first, step))) = (encoding.component_ids, id_positions) {
                for (index, id) in ids.into_iter().enumerate() {
                    segment[first + index * step] = id;
                }
            }
            match marker {
                // libtiff writes DQT and DHT to JPEGTables and no JFIF APP0 to the blocks
                0xDB | 0xC4 => tables.extend_from_slice(&segment),
                0xE0 => {}
                0xDA => {
                    block.extend_from_slice(&segment);
                    block.extend_from_slice(&stream[end..]);
                    break;
                }
                _ => block.extend_from_slice(&segment),
            }
            at = end;
        }
        tables.extend_from_slice(&[0xFF, 0xD9]);
        (tables, block)
    }

    fn with_shared_tables(encoded: Vec<(Vec<u8>, Vec<u8>)>) -> (Vec<u8>, Vec<Vec<u8>>) {
        let (tables, blocks): (Vec<Vec<u8>>, Vec<Vec<u8>>) = encoded.into_iter().unzip();
        assert!(
            tables.windows(2).all(|pair| pair[0] == pair[1]),
            "jpeg-encoder wrote different tables for different blocks"
        );
        (tables[0].clone(), blocks)
    }

    fn three_band_jpeg_ifd(photometric: u16, encoding: JpegEncoding) -> TestIfd {
        let (tables, blocks) = with_shared_tables(
            coded_tiles(|col, row| smooth_samples(col, row, &[0, 1, 2]))
                .iter()
                .map(|tile| libtiff_jpeg(tile, (CODED_SIDE, CODED_SIDE), encoding))
                .collect(),
        );
        let mut entries = byte_image_entries(CODED_SIZE, CODED_SIDE, 3, 7, photometric);
        entries.push((347, 7, tables));
        TestIfd {
            entries,
            blocks,
            striped: false,
        }
    }

    // jpeg-encoder converts rgb input to YCbCr, as libtiff does for PhotometricInterpretation 6
    const YCBCR_JPEG: JpegEncoding = JpegEncoding {
        color: jpeg_encoder::ColorType::Rgb,
        sampling: jpeg_encoder::SamplingFactor::F_2_2,
        component_ids: None,
    };

    const GREYSCALE_JPEG: JpegEncoding = JpegEncoding {
        color: jpeg_encoder::ColorType::Luma,
        sampling: jpeg_encoder::SamplingFactor::F_1_1,
        component_ids: None,
    };

    #[test]
    fn ycbcr_jpeg_tiles_with_shared_tables_read_as_rgb() {
        let tiff = assemble_tiff(&[three_band_jpeg_ifd(6, YCBCR_JPEG)]);
        let reader = CogReader::open(tiff.as_slice()).unwrap();
        assert_eq!(reader.levels()[0].compression(), 7);
        let (width, height) = CODED_SIZE;
        let bands = reader.read_window_typed(0, 0, 0, width, height).unwrap();
        assert_eq!(bands.len(), 3);
        assert_bands_near(&bands, CODED_SIZE, JPEG_TOLERANCE);
    }

    #[test]
    fn rgb_jpeg_tiles_read_without_colour_conversion() {
        // jpeg-encoder writes ycbcr input unconverted, so the components are R, G and B
        let rgb = |component_ids| JpegEncoding {
            color: jpeg_encoder::ColorType::Ycbcr,
            sampling: jpeg_encoder::SamplingFactor::F_1_1,
            component_ids,
        };
        let (width, height) = CODED_SIZE;
        let tiff = assemble_tiff(&[three_band_jpeg_ifd(2, rgb(Some(*b"RGB")))]);
        let reader = CogReader::open(tiff.as_slice()).unwrap();
        let bands = reader.read_window_typed(0, 0, 0, width, height).unwrap();
        assert_bands_near(&bands, CODED_SIZE, JPEG_TOLERANCE);

        // jpeg-encoder component ids are 0, 1, 2, and zune-jpeg and libjpeg-turbo decode those as YCbCr
        let mislabelled = assemble_tiff(&[three_band_jpeg_ifd(2, rgb(None))]);
        let reader = CogReader::open(mislabelled.as_slice()).unwrap();
        let err = reader
            .read_window_typed(0, 0, 0, width, height)
            .unwrap_err()
            .to_string();
        assert!(err.contains("PhotometricInterpretation"), "{err}");
    }

    #[test]
    fn greyscale_jpeg_strips_read_through_a_short_last_strip() {
        let (width, height, rows_per_strip) = (20usize, 21usize, 8usize);
        let (tables, blocks) = with_shared_tables(
            (0..height.div_ceil(rows_per_strip))
                .map(|strip| {
                    let row0 = strip * rows_per_strip;
                    let rows = rows_per_strip.min(height - row0);
                    let pixels: Vec<u8> = (row0..row0 + rows)
                        .flat_map(|row| (0..width).map(move |col| smooth_sample(col, row, 0)))
                        .collect();
                    libtiff_jpeg(&pixels, (width, rows), GREYSCALE_JPEG)
                })
                .collect(),
        );
        let mut entries = byte_image_entries((width, height), rows_per_strip, 1, 7, 1);
        entries.retain(|entry| !matches!(entry.0, 322 | 323));
        entries.push(shorts(278, &[rows_per_strip as u16]));
        entries.push((347, 7, tables));
        let tiff = assemble_tiff(&[TestIfd {
            entries,
            blocks,
            striped: true,
        }]);
        let reader = CogReader::open(tiff.as_slice()).unwrap();
        let bands = reader.read_window_typed(0, 0, 0, width, height).unwrap();
        assert_bands_near(&bands, (width, height), JPEG_TOLERANCE);
    }

    #[test]
    fn band_interleaved_jpeg_reads_each_band_from_its_own_greyscale_block() {
        let (tables, blocks) = with_shared_tables(
            (0..3)
                .flat_map(|band| coded_tiles(|col, row| smooth_samples(col, row, &[band])))
                .map(|tile| libtiff_jpeg(&tile, (CODED_SIDE, CODED_SIDE), GREYSCALE_JPEG))
                .collect(),
        );
        let mut entries = byte_image_entries(CODED_SIZE, CODED_SIDE, 3, 7, 2);
        replace_entry(&mut entries, shorts(284, &[2]));
        entries.push((347, 7, tables));
        let tiff = assemble_tiff(&[TestIfd {
            entries,
            blocks,
            striped: false,
        }]);
        let reader = CogReader::open(tiff.as_slice()).unwrap();
        let (width, height) = CODED_SIZE;
        let bands = reader.read_window_typed(0, 0, 0, width, height).unwrap();
        assert_eq!(bands.len(), 3);
        assert_bands_near(&bands, CODED_SIZE, JPEG_TOLERANCE);
    }

    #[test]
    fn a_jpeg_cog_with_a_mask_ifd_blanks_the_masked_pixels() {
        let opaque = |col: usize, row: usize| !(col + row).is_multiple_of(4);
        let (width, height) = CODED_SIZE;
        let mask = TestIfd {
            entries: vec![
                longs(254, &[4]),
                shorts(256, &[width as u16]),
                shorts(257, &[height as u16]),
                shorts(258, &[8]),
                shorts(259, &[1]),
                shorts(262, &[4]),
                shorts(277, &[1]),
                shorts(322, &[CODED_SIDE as u16]),
                shorts(323, &[CODED_SIDE as u16]),
                shorts(339, &[1]),
            ],
            blocks: coded_tiles(|col, row| vec![if opaque(col, row) { 255 } else { 0 }]),
            striped: false,
        };
        let tiff = assemble_tiff(&[three_band_jpeg_ifd(6, YCBCR_JPEG), mask]);
        let reader = CogReader::open(tiff.as_slice()).unwrap();
        let window = reader.read_window_bands(0, 0, 0, width, height).unwrap();
        assert_eq!(window.len(), 3);
        for (band, data) in window.iter().enumerate() {
            for row in 0..height {
                for col in 0..width {
                    let got = data[row * width + col];
                    if !opaque(col, row) {
                        assert!(got.is_nan(), "band {band} at {col},{row}: {got}");
                        continue;
                    }
                    let want = f64::from(smooth_sample(col, row, band));
                    assert!(
                        (got - want).abs() <= f64::from(JPEG_TOLERANCE),
                        "band {band} at {col},{row}: {got} vs {want}"
                    );
                }
            }
        }
    }

    #[test]
    fn jpeg_and_webp_layouts_libtiff_does_not_write_are_refused_at_open() {
        let refusal =
            |compression: u16, samples: usize, photometric: u16, changes: Vec<TiffEntry>| {
                let mut entries =
                    byte_image_entries(CODED_SIZE, CODED_SIDE, samples, compression, photometric);
                for entry in changes {
                    replace_entry(&mut entries, entry);
                }
                open_err(&assemble_tiff(&[TestIfd {
                    entries,
                    blocks: vec![vec![0xFF, 0xD8, 0xFF, 0xD9]; 4],
                    striped: false,
                }]))
            };
        let cases = [
            (
                refusal(7, 1, 1, vec![shorts(258, &[12])]),
                "jpeg compression with 12 bit",
            ),
            (
                refusal(7, 1, 1, vec![shorts(317, &[2])]),
                "predictor 2 with jpeg",
            ),
            (
                refusal(50001, 3, 2, vec![shorts(317, &[2])]),
                "predictor 2 with webp",
            ),
            (
                refusal(50001, 3, 2, vec![shorts(284, &[2])]),
                "webp compression with 3 samples per pixel and PlanarConfiguration 2",
            ),
            (
                refusal(7, 3, 6, vec![shorts(284, &[2])]),
                "PhotometricInterpretation 6",
            ),
            (refusal(7, 4, 2, Vec::new()), "4 samples per pixel"),
            (
                refusal(7, 1, 1, vec![(347, 7, vec![0xFF, 0xD8, 0xFF, 0xDB])]),
                "JPEGTables",
            ),
        ];
        for (err, needle) in cases {
            assert!(err.contains(needle), "{needle}: {err}");
        }
    }

    fn webp_tiff(samples: usize, encoded_bands: &[usize], color: image_webp::ColorType) -> Vec<u8> {
        let side = CODED_SIDE as u32;
        let blocks = coded_tiles(|col, row| smooth_samples(col, row, encoded_bands))
            .iter()
            .map(|tile| {
                let mut stream = Vec::new();
                image_webp::WebPEncoder::new(&mut stream)
                    .encode(tile, side, side, color)
                    .unwrap();
                stream
            })
            .collect();
        assemble_tiff(&[TestIfd {
            entries: byte_image_entries(CODED_SIZE, CODED_SIDE, samples, 50001, 2),
            blocks,
            striped: false,
        }])
    }

    #[test]
    fn lossless_webp_tiles_read_back_exactly() {
        let (width, height) = CODED_SIZE;
        for (samples, color) in [
            (3, image_webp::ColorType::Rgb8),
            (4, image_webp::ColorType::Rgba8),
        ] {
            let bands: Vec<usize> = (0..samples).collect();
            let tiff = webp_tiff(samples, &bands, color);
            let reader = CogReader::open(tiff.as_slice()).unwrap();
            assert_eq!(reader.levels()[0].compression(), 50001);
            let read = reader.read_window_typed(0, 0, 0, width, height).unwrap();
            assert_eq!(read.len(), samples);
            assert_bands_near(&read, CODED_SIZE, 0);
        }
    }

    #[test]
    fn an_rgb_webp_block_in_a_four_band_tiff_reads_opaque_alpha() {
        let (width, height) = CODED_SIZE;
        let tiff = webp_tiff(4, &[0, 1, 2], image_webp::ColorType::Rgb8);
        let read = CogReader::open(tiff.as_slice())
            .unwrap()
            .read_window_typed(0, 0, 0, width, height)
            .unwrap();
        assert_bands_near(&read[..3], CODED_SIZE, 0);
        let TypedSamples::U8 { values, .. } = &read[3] else {
            panic!("an 8 bit unsigned tiff reads as U8");
        };
        assert!(values.iter().all(|&alpha| alpha == u8::MAX));

        let tiff = webp_tiff(3, &[0, 1, 2, 3], image_webp::ColorType::Rgba8);
        let err = CogReader::open(tiff.as_slice())
            .unwrap()
            .read_window_typed(0, 0, 0, width, height)
            .unwrap_err()
            .to_string();
        assert!(err.contains("4 bands"), "{err}");
    }

    #[test]
    fn jpeg_and_webp_blocks_of_another_size_than_their_tile_are_refused_before_decoding() {
        let read_error = |tiff: Vec<u8>| {
            CogReader::open(tiff.as_slice())
                .unwrap()
                .read_window_typed(0, 0, 0, 1, 1)
                .unwrap_err()
                .to_string()
        };
        let mut jpeg = three_band_jpeg_ifd(6, YCBCR_JPEG);
        let block = &mut jpeg.blocks[0];
        let frame_header = block
            .windows(2)
            .position(|marker| marker == [0xFF, 0xC0])
            .unwrap();
        // jpeg SOF0 has the height and then the width as 16 bit numbers from byte 5
        block[frame_header + 5..frame_header + 9]
            .copy_from_slice(&[65500u16.to_be_bytes(), 65500u16.to_be_bytes()].concat());
        let error = read_error(assemble_tiff(&[jpeg]));
        assert!(
            error.contains("jpeg block is 65500x65500 pixels, and its tile is 16x16"),
            "{error}"
        );

        // 8 by 32 pixels have as many samples as the 16 by 16 tile
        let mut stream = Vec::new();
        image_webp::WebPEncoder::new(&mut stream)
            .encode(&[50; 8 * 32 * 3], 8, 32, image_webp::ColorType::Rgb8)
            .unwrap();
        let error = read_error(assemble_tiff(&[TestIfd {
            entries: byte_image_entries(CODED_SIZE, CODED_SIDE, 3, 50001, 2),
            blocks: vec![stream; 4],
            striped: false,
        }]));
        assert!(
            error.contains("webp block is 8x32 pixels, and its tile is 16x16"),
            "{error}"
        );
    }

    fn ascii(tag: u16, text: &str) -> TiffEntry {
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(0);
        (tag, 2, bytes)
    }

    const ROW_MAJOR_TRANSFORMATION: [f64; 16] = [
        0.5, 0.0, 0.0, 10.0, 0.0, -0.25, 0.0, 50.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ];

    fn transformation_only_tiff(gdal_metadata: &str) -> Vec<u8> {
        let mut entries = byte_image_entries((2, 2), 16, 1, 1, 1);
        entries.retain(|entry| entry.0 != 33550 && entry.0 != 33922);
        // tiff NewSubfileType 2 is FILETYPE_PAGE
        entries.push(longs(254, &[2]));
        entries.push(doubles(34264, &ROW_MAJOR_TRANSFORMATION));
        entries.push(ascii(42112, gdal_metadata));
        let tile: Vec<u8> = (0..=255).collect();
        assemble_tiff(&[TestIfd {
            entries,
            blocks: vec![tile],
            striped: false,
        }])
    }

    #[test]
    fn directories_read_a_transformation_only_page_with_its_gdal_metadata_and_samples() {
        let tiff = transformation_only_tiff(
            "<GDALMetadata>\n  <Item name=\"grid_name\">child</Item>\n  \
             <Item name=\"parent_grid_name\">parent &amp;amp; co</Item>\n  \
             <Item name=\"DESCRIPTION\" sample=\"0\" role=\"description\">latitude_offset</Item>\n  \
             <Item name=\"SCALE\" sample=\"0\" role=\"scale\">0.001</Item>\n  \
             <Item name=\"grid_name\">renamed</Item>\n</GDALMetadata>",
        );
        let grids = GeoTiffDirectories::open(tiff.as_slice()).unwrap();
        assert_eq!(grids.directories().len(), 1);
        let directory = &grids.directories()[0];
        assert_eq!(directory.new_subfile_type, 2);
        assert_eq!(
            directory.model_transformation,
            Some(ROW_MAJOR_TRANSFORMATION)
        );
        assert_eq!(directory.model_pixel_scale, None);
        assert!(directory.model_tiepoints.is_empty());
        assert_eq!(directory.layout.pixel_width, 0.5);
        assert_eq!(directory.layout.pixel_height, 0.25);
        assert_eq!(directory.planar_configuration, 1);
        assert_eq!(directory.photometric_interpretation, Some(1));
        assert_eq!(directory.geo_keys.short(2048), Some(4326));
        let item =
            |name: &str, sample: Option<u32>, role: Option<&str>, value: &str| GdalMetadataItem {
                name: name.into(),
                sample,
                role: role.map(Into::into),
                value: value.into(),
            };
        assert_eq!(
            directory.gdal_metadata,
            vec![
                item("grid_name", None, None, "child"),
                item("parent_grid_name", None, None, "parent & co"),
                item(
                    "DESCRIPTION",
                    Some(0),
                    Some("description"),
                    "latitude_offset"
                ),
                item("SCALE", Some(0), Some("scale"), "0.001"),
                item("grid_name", None, None, "renamed"),
            ]
        );
        assert_eq!(
            directory.gdal_metadata_item("grid_name", None),
            Some("renamed")
        );
        assert_eq!(
            directory.gdal_metadata_item("DESCRIPTION", Some(0)),
            Some("latitude_offset")
        );
        assert_eq!(directory.gdal_metadata_item("DESCRIPTION", None), None);

        let bands = grids.read_window_typed(0, 0, 0, 2, 2).unwrap();
        let TypedSamples::U8 { values, nodata } = &bands[0] else {
            panic!("an 8 bit unsigned tiff reads as U8");
        };
        assert_eq!(*nodata, None);
        // the 16 pixel tile stores each pixel's index in the tile
        assert_eq!(values, &[0, 1, 16, 17]);
        let err = grids
            .read_window_typed(1, 0, 0, 2, 2)
            .unwrap_err()
            .to_string();
        assert!(err.contains("no ifd 1"), "{err}");
    }

    #[test]
    fn directories_refuse_gdal_metadata_items_they_cannot_place() {
        for (xml, expected) in [
            (
                "<Item name=\"DESCRIPTION\" sample=\"first\">x</Item>",
                "not a band index",
            ),
            ("<Item sample=\"0\">x</Item>", "no name"),
            ("<Item name=\"TYPE\">HORIZONTAL_OFFSET", "no closing tag"),
            ("<Item name=\"TYPE", "ends inside"),
        ] {
            let err = match GeoTiffDirectories::open(transformation_only_tiff(xml).as_slice()) {
                Err(err) => err.to_string(),
                Ok(_) => panic!("{xml} opened"),
            };
            assert!(err.contains(expected), "{xml}: {err}");
        }
    }

    #[test]
    fn gdal_metadata_values_decode_entities_twice_and_items_without_text_drop_as_in_gdal() {
        let tiff = transformation_only_tiff(
            "<GDALMetadata>\n  \
             <Item name=\"target_crs_wkt\">VERTCRS[&amp;quot;IGN 1962&amp;quot;]</Item>\n  \
             <Item name=\"entities\">&lt;a&gt; &AMP;amp; &apos;b&apos; &#233;&#x41;&#X42;&#0;</Item>\n  \
             <Item name=\"grid_name\"></Item>\n  \
             <Item name=\"blank\">  \n  </Item>\n  \
             <Item name=\"wkt\">\r\n  GEODCRS[\"x\",\r\n    ID[\"EPSG\",1]]\r\n</Item>\n  \
             <Item name=\"a&amp;b\" sample=\"0\" role=\"unit&amp;amp;type\">metre</Item>\n  \
             <Item name=\"cut\">kept &bogus; dropped</Item>\n\
             </GDALMetadata>",
        );
        let grids = GeoTiffDirectories::open(tiff.as_slice()).unwrap();
        let item =
            |name: &str, sample: Option<u32>, role: Option<&str>, value: &str| GdalMetadataItem {
                name: name.into(),
                sample,
                role: role.map(Into::into),
                value: value.into(),
            };
        assert_eq!(
            grids.directories()[0].gdal_metadata,
            vec![
                item("target_crs_wkt", None, None, "VERTCRS[\"IGN 1962\"]"),
                item("entities", None, None, "<a> & 'b' \u{e9}AB"),
                item(
                    "wkt",
                    None,
                    None,
                    "GEODCRS[\"x\",\r\n    ID[\"EPSG\",1]]\r\n"
                ),
                item("a&b", Some(0), Some("unit&amp;type"), "metre"),
                item("cut", None, None, "kept "),
            ]
        );
    }

    #[test]
    fn gdal_metadata_with_escaped_entities_reads_as_gdalinfo_reports_it() {
        let grid = "fr_ign_ggker08v2";
        let tif = std::fs::read(fixture_path(&format!("{grid}.tif"))).unwrap();
        let grids = GeoTiffDirectories::open(tif.as_slice()).unwrap();
        let gdalinfo: serde_json::Value =
            serde_json::from_str(&fixture_text(&format!("{grid}.gdalinfo.1.json"))).unwrap();
        let directory = &grids.directories()[0];
        assert_matches_gdalinfo(directory, &gdalinfo, grid);
        let wkt = directory
            .gdal_metadata_item("target_crs_wkt", None)
            .unwrap();
        assert!(
            wkt.starts_with("VERTCRS[\"IGN 1962 (KERGUELEN)\","),
            "{wkt}"
        );
    }

    #[test]
    fn a_proj_grid_of_horizontally_differenced_floats_reads_as_libtiff_and_gdalinfo_report_it() {
        let grid = "dk_sdfi_s45b_2022";
        let tif = std::fs::read(fixture_path(&format!("{grid}.tif"))).unwrap();
        let grids = GeoTiffDirectories::open(tif.as_slice()).unwrap();
        let [directory] = grids.directories() else {
            panic!("{grid} has one ifd");
        };
        assert_eq!(directory.layout.predictor(), 2);
        assert_eq!(directory.layout.sample_format(), SampleFormat::F32);
        let dumped = tiffdump_directories(&fixture_text(&format!("{grid}.tiffdump.txt")));
        assert_matches_tiffdump(directory, &dumped[0], grid);
        let gdalinfo: serde_json::Value =
            serde_json::from_str(&fixture_text(&format!("{grid}.gdalinfo.1.json"))).unwrap();
        assert_matches_gdalinfo(directory, &gdalinfo, grid);
        let decoded = tiffinfo_blocks(&fixture_text(&format!("{grid}.tiffinfo.txt")));
        assert_eq!(
            assert_samples_match_libtiff(&grids, 0, &decoded[0]),
            2 * 6 * 157 * 2
        );
    }

    #[test]
    fn missing_sample_format_and_bits_take_the_tiff_defaults() {
        let mut entries = byte_image_entries((2, 2), 16, 1, 1, 1);
        entries.retain(|entry| entry.0 != 339);
        let tiff = assemble_tiff(&[TestIfd {
            entries: entries.clone(),
            blocks: vec![vec![0; 256]],
            striped: false,
        }]);
        let reader = CogReader::open(tiff.as_slice()).unwrap();
        assert_eq!(reader.levels()[0].sample_format(), SampleFormat::U8);

        entries.retain(|entry| entry.0 != 258);
        let tiff = assemble_tiff(&[TestIfd {
            entries,
            blocks: vec![vec![0; 256]],
            striped: false,
        }]);
        let reader = CogReader::open(tiff.as_slice()).unwrap();
        assert_eq!(reader.levels()[0].sample_format(), SampleFormat::U8);
        assert_eq!(reader.read_window(0, 0, 0, 2, 2).unwrap(), vec![0.0; 4]);
    }

    #[test]
    fn an_ifd_with_rpcs_and_no_geotransform_opens_without_a_pixel_grid() {
        let mut entries = byte_image_entries((2, 2), 16, 1, 1, 1);
        entries.retain(|entry| !matches!(entry.0, 33550 | 33922));
        let values: Vec<f64> = (0..92).map(f64::from).collect();
        entries.push(doubles(RPC_COEFFICIENT_TAG, &values));
        let tiff = assemble_tiff(&[TestIfd {
            entries,
            blocks: vec![vec![7; 256]],
            striped: false,
        }]);
        let reader = CogReader::open(tiff.as_slice()).unwrap();
        assert!(matches!(reader.georeferencing(), Georeferencing::Rpc));
        assert_eq!(reader.geo_keys().epsg(), Some(4326));
        let err = reader.meta().unwrap_err().to_string();
        assert!(err.contains("RPCs"), "{err}");
        assert_eq!(reader.read_window(0, 0, 0, 2, 2).unwrap(), vec![7.0; 4]);
        let rpc = reader.rpc_coefficients().unwrap().unwrap();
        assert_eq!(
            (rpc.line_offset, rpc.longitude_offset, rpc.height_scale),
            (2.0, 5.0, 11.0)
        );
        assert_eq!(rpc.line_numerator[0], 12.0);
        assert_eq!(rpc.line_denominator[0], 32.0);
        assert_eq!(rpc.sample_numerator[0], 52.0);
        assert_eq!(rpc.sample_denominator[19], 91.0);
    }

    #[test]
    fn rpc_coefficients_refuse_a_tag_without_92_values() {
        let mut entries = byte_image_entries((2, 2), 16, 1, 1, 1);
        entries.push(doubles(RPC_COEFFICIENT_TAG, &[0.0; 90]));
        let tiff = assemble_tiff(&[TestIfd {
            entries,
            blocks: vec![vec![7; 256]],
            striped: false,
        }]);
        let reader = CogReader::open(tiff.as_slice()).unwrap();
        let err = reader.rpc_coefficients().unwrap_err().to_string();
        assert!(err.contains("holds 90 values"), "{err}");
    }

    #[test]
    fn an_outside_geotransform_georeferences_every_level() {
        let mut full = byte_image_entries((4, 4), 16, 1, 1, 1);
        full.retain(|entry| !matches!(entry.0, 33550 | 33922));
        let mut overview = byte_image_entries((2, 2), 16, 1, 1, 1);
        overview.retain(|entry| !matches!(entry.0, 33550 | 33922 | 34735));
        overview.push(longs(254, &[1]));
        let tiff = assemble_tiff(&[
            TestIfd {
                entries: full,
                blocks: vec![(0..=255).collect()],
                striped: false,
            },
            TestIfd {
                entries: overview,
                blocks: vec![vec![0; 256]],
                striped: false,
            },
        ]);
        let reader = CogReader::open(tiff.as_slice()).unwrap();
        assert!(matches!(reader.georeferencing(), Georeferencing::Missing));
        let reader = reader.with_geotransform([10.0, 0.5, 0.0, 20.0, 0.0, 0.5]);
        let meta = reader.meta().unwrap();
        assert_eq!((meta.origin_x, meta.origin_y), (10.0, 22.0));
        assert_eq!((meta.pixel_width, meta.pixel_height), (0.5, 0.5));
        let sizes: Vec<_> = reader
            .levels()
            .iter()
            .map(|level| (level.pixel_width, level.pixel_height))
            .collect();
        assert_eq!(sizes, [(0.5, 0.5), (1.0, 1.0)]);
        // a positive row step stores the southernmost row first, so the last row reads first
        assert_eq!(reader.read_window(0, 0, 0, 1, 1).unwrap(), vec![48.0]);
    }

    #[test]
    fn packbits_runs_decode_as_the_tiff_6_specification_example() {
        // tiff 6.0 section 9 packs these 24 bytes into the 15 below
        let packed = [
            0xFE, 0xAA, 0x02, 0x80, 0x00, 0x2A, 0xFD, 0xAA, 0x03, 0x80, 0x00, 0x2A, 0x22, 0xF7,
            0xAA,
        ];
        let unpacked = [
            0xAA, 0xAA, 0xAA, 0x80, 0x00, 0x2A, 0xAA, 0xAA, 0xAA, 0xAA, 0x80, 0x00, 0x2A, 0x22,
            0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA,
        ];
        assert_eq!(packbits_decoded(&packed, 24).unwrap(), unpacked);
        let err = packbits_decoded(&packed[..4], 24).unwrap_err().to_string();
        assert!(err.contains("ends inside a run"), "{err}");
    }

    #[test]
    fn half_floats_widen_exactly_including_subnormals_and_infinities() {
        assert_eq!(f32_of_half(0x3C00), 1.0);
        assert_eq!(f32_of_half(0xC000), -2.0);
        assert_eq!(f32_of_half(0x7BFF), 65504.0);
        assert_eq!(f32_of_half(0x0001), 2f32.powi(-24));
        assert_eq!(f32_of_half(0x7C00), f32::INFINITY);
        assert_eq!(f32_of_half(0xFC00), f32::NEG_INFINITY);
        assert!(f32_of_half(0x7E00).is_nan());
    }

    #[test]
    fn packed_rows_unpack_most_significant_bit_first_and_start_on_a_byte() {
        // three 4 bit samples a row fill a byte and a half, and the next row starts on a new byte
        let raw = [0x12, 0x30, 0xAB, 0xC0];
        assert_eq!(
            unpacked_bits(&raw, 3, 4, SampleFormat::U8),
            [1, 2, 3, 10, 11, 12]
        );
        // two 12 bit samples a row fill three bytes
        let raw = [0xFE, 0xDC, 0xBA];
        assert_eq!(
            unpacked_bits(&raw, 2, 12, SampleFormat::U16),
            [0xEDu8, 0x0F, 0xBA, 0x0C]
        );
    }

    #[test]
    fn directories_refuse_an_ifd_without_georeferencing() {
        let mut entries = byte_image_entries((2, 2), 16, 1, 1, 1);
        entries.retain(|entry| entry.0 != 33922);
        let tiff = assemble_tiff(&[TestIfd {
            entries,
            blocks: vec![vec![0; 256]],
            striped: false,
        }]);
        let err = match GeoTiffDirectories::open(tiff.as_slice()) {
            Err(err) => err.to_string(),
            Ok(_) => panic!("a scale with no tiepoint opened"),
        };
        assert!(err.contains("ModelTiepoint"), "{err}");
    }

    #[test]
    fn directories_refuse_blocks_larger_than_proj_reads_and_cog_reader_does_not() {
        let side: u16 = 16384;
        let entries = vec![
            shorts(256, &[side]),
            shorts(257, &[side]),
            shorts(258, &[8]),
            shorts(259, &[1]),
            shorts(262, &[1]),
            shorts(277, &[1]),
            shorts(339, &[1]),
            doubles(33550, &[1.0, 1.0, 0.0]),
            doubles(33922, &[0.0, 0.0, 0.0, 5.0, 55.0, 0.0]),
            shorts(34735, &[1, 1, 0, 1, 2048, 0, 1, 4326]),
        ];
        // tiff RowsPerStrip left out makes the whole image one strip
        let tiff = assemble_tiff(&[TestIfd {
            entries,
            blocks: vec![vec![0]],
            striped: true,
        }]);
        let err = match GeoTiffDirectories::open(tiff.as_slice()) {
            Err(err) => err.to_string(),
            Ok(_) => panic!("a 256 MiB strip opened"),
        };
        assert!(err.contains("268435456 bytes"), "{err}");
        assert!(CogReader::open(tiff.as_slice()).is_ok());
    }

    #[test]
    fn ifd_chains_that_loop_or_ifds_of_too_many_entries_are_refused() {
        let ifd = || TestIfd {
            entries: byte_image_entries((2, 2), 16, 1, 1, 1),
            blocks: vec![vec![0; 256]],
            striped: false,
        };
        let mut tiff = assemble_tiff(&[ifd(), ifd()]);
        let chain = ifd_chain(&tiff);
        let next_at = chain[1].offset as usize + 2 + chain[1].entries.len() * 12;
        tiff[next_at..next_at + 4].copy_from_slice(&8u32.to_le_bytes());
        let looping = "ifd chain returns to the ifd at byte 8";
        assert!(open_err(&tiff).contains(looping));
        let err = match GeoTiffDirectories::open(tiff.as_slice()) {
            Err(err) => err.to_string(),
            Ok(_) => panic!("a looping ifd chain opened"),
        };
        assert!(err.contains(looping), "{err}");
        let opened = match GeoTiffDirectories::open_before_refusal(tiff.as_slice()) {
            Ok(opened) => opened,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(opened.readable.directories().len(), 2);
        let refusal = opened.refusal.expect("the loop back to ifd 0 is refused");
        assert!(refusal.to_string().contains(looping), "{refusal}");

        let mut crowded = b"II".to_vec();
        push_u16(&mut crowded, 42);
        push_u32(&mut crowded, 8);
        push_u16(&mut crowded, 5000);
        let err = open_err(&crowded);
        assert!(err.contains("5000 entries"), "{err}");
    }

    fn fixture_path(name: &str) -> String {
        format!(
            "{}/tests/fixtures/proj_grids/{name}",
            env!("CARGO_MANIFEST_DIR")
        )
    }

    fn fixture_text(name: &str) -> String {
        std::fs::read_to_string(fixture_path(name)).unwrap()
    }

    // tiffdump prints `Name (tag) TYPE (code) count<values>`, or the bare tag number for tags it has no name for
    fn tiffdump_directories(dump: &str) -> Vec<std::collections::HashMap<u16, Vec<String>>> {
        let mut directories = Vec::new();
        for line in dump.lines() {
            if line.starts_with("Directory ") {
                directories.push(std::collections::HashMap::new());
                continue;
            }
            let (Some(directory), Some(values_at)) = (directories.last_mut(), line.find('<'))
            else {
                continue;
            };
            let first = line.split_whitespace().next().expect("a non-empty line");
            let tag = first.parse::<u16>().unwrap_or_else(|_| {
                let named = line
                    .split_once(" (")
                    .expect("a tag number in parentheses")
                    .1;
                named.split(')').next().unwrap().parse().unwrap()
            });
            let values = line[values_at + 1..line.len() - 1]
                .split_whitespace()
                .map(str::to_owned)
                .collect();
            directory.insert(tag, values);
        }
        directories
    }

    enum BlockPosition {
        Strip(usize),
        Tile {
            row: usize,
            column: usize,
            sample: Option<usize>,
        },
    }

    // tiffinfo -d prints each block libtiff decodes as `Strip n:` or `Tile (row,column[,sample]):` and then its bytes in hex
    fn tiffinfo_blocks(dump: &str) -> Vec<Vec<(BlockPosition, Vec<u8>)>> {
        let mut directories: Vec<Vec<(BlockPosition, Vec<u8>)>> = Vec::new();
        for line in dump.lines() {
            if line.starts_with("=== TIFF directory") {
                directories.push(Vec::new());
                continue;
            }
            let Some(blocks) = directories.last_mut() else {
                continue;
            };
            let strip = line
                .strip_prefix("Strip ")
                .and_then(|rest| rest.strip_suffix(':'));
            let tile = line
                .strip_prefix("Tile (")
                .and_then(|rest| rest.strip_suffix("):"));
            if let Some(strip) = strip {
                blocks.push((BlockPosition::Strip(strip.parse().unwrap()), Vec::new()));
            } else if let Some(tile) = tile {
                let numbers: Vec<usize> = tile.split(',').map(|n| n.parse().unwrap()).collect();
                let position = BlockPosition::Tile {
                    row: numbers[0],
                    column: numbers[1],
                    sample: numbers.get(2).copied(),
                };
                blocks.push((position, Vec::new()));
            } else if let Some((_, bytes)) = blocks.last_mut() {
                bytes.extend(
                    line.split_whitespace()
                        .map(|hex| u8::from_str_radix(hex, 16).unwrap()),
                );
            }
        }
        directories
    }

    fn assert_matches_tiffdump(
        directory: &GeoTiffDirectory,
        entries: &std::collections::HashMap<u16, Vec<String>>,
        what: &str,
    ) {
        let integer = |tag: u16| {
            entries
                .get(&tag)
                .map(|values| values[0].parse::<u64>().unwrap())
        };
        let layout = &directory.layout;
        assert_eq!(integer(256), Some(layout.width as u64), "{what} width");
        assert_eq!(integer(257), Some(layout.height as u64), "{what} height");
        assert_eq!(integer(277), Some(layout.samples as u64), "{what} samples");
        assert_eq!(
            integer(259),
            Some(u64::from(layout.compression())),
            "{what}"
        );
        assert_eq!(integer(317), Some(u64::from(layout.predictor())), "{what}");
        assert_eq!(
            integer(284),
            Some(u64::from(directory.planar_configuration)),
            "{what} planar configuration"
        );
        assert_eq!(
            integer(262),
            directory.photometric_interpretation.map(u64::from),
            "{what} photometric interpretation"
        );
        // tiff NewSubfileType is 0 when the tag is absent
        assert_eq!(
            integer(254).unwrap_or(0),
            u64::from(directory.new_subfile_type),
            "{what} subfile type"
        );
        assert_eq!(entries.contains_key(&322), layout.tiled(), "{what} tiled");
        if layout.tiled() {
            assert_eq!(integer(322), Some(layout.tile_width as u64), "{what}");
            assert_eq!(integer(323), Some(layout.tile_height as u64), "{what}");
        } else {
            assert_eq!(integer(278), Some(layout.tile_height as u64), "{what}");
        }
        // tiffdump prints doubles with six significant digits
        let close = |tag: u16, read: &[f64]| {
            let printed: Vec<f64> = entries[&tag].iter().map(|v| v.parse().unwrap()).collect();
            assert_eq!(printed.len(), read.len(), "{what} tag {tag}");
            for (printed, read) in printed.iter().zip(read) {
                assert!(
                    (printed - read).abs() <= 5e-6 * read.abs(),
                    "{what} tag {tag}: tiffdump {printed}, read {read}"
                );
            }
        };
        close(
            33550,
            directory
                .model_pixel_scale
                .expect("ModelPixelScale")
                .as_slice(),
        );
        close(33922, directory.model_tiepoints.concat().as_slice());
        assert_eq!(
            entries.contains_key(&34264),
            directory.model_transformation.is_some(),
            "{what} transformation"
        );
    }

    fn assert_metadata_matches_gdalinfo(
        directory: &GeoTiffDirectory,
        gdalinfo: &serde_json::Value,
        what: &str,
    ) {
        let dataset = gdalinfo["metadata"][""].as_object().unwrap();
        // gdal lists TIFF tags as TIFFTAG_ items and GTRasterTypeGeoKey as AREA_OR_POINT beside the GDAL_METADATA items
        let gdal_items: Vec<_> = dataset
            .iter()
            .filter(|(name, _)| !name.starts_with("TIFFTAG_") && *name != "AREA_OR_POINT")
            .collect();
        let dataset_items = directory
            .gdal_metadata
            .iter()
            .filter(|item| item.sample.is_none())
            .count();
        assert_eq!(dataset_items, gdal_items.len(), "{what} dataset items");
        for (name, value) in gdal_items {
            assert_eq!(
                directory.gdal_metadata_item(name, None),
                value.as_str(),
                "{what} {name}"
            );
        }
        let bands = gdalinfo["bands"].as_array().unwrap();
        assert_eq!(bands.len(), directory.layout.samples, "{what} bands");
        for (index, band) in bands.iter().enumerate() {
            let sample = Some(index as u32);
            let band_item = |name: &str| directory.gdal_metadata_item(name, sample);
            assert_eq!(
                band_item("DESCRIPTION"),
                band["description"].as_str(),
                "{what}"
            );
            assert_eq!(band_item("UNITTYPE"), band["unit"].as_str(), "{what}");
            for role in ["offset", "scale"] {
                let read = directory
                    .gdal_metadata
                    .iter()
                    .find(|item| item.sample == sample && item.role.as_deref() == Some(role))
                    .map(|item| item.value.parse::<f64>().unwrap());
                assert_eq!(read, band[role].as_f64(), "{what} band {index} {role}");
            }
            let mut band_items: Vec<(&str, &str)> = directory
                .gdal_metadata
                .iter()
                .filter(|item| item.sample == sample && item.role.is_none())
                .map(|item| (item.name.as_str(), item.value.as_str()))
                .collect();
            let mut gdal_band_items: Vec<(&str, &str)> = band["metadata"][""]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(name, value)| (name.as_str(), value.as_str().unwrap()))
                .collect();
            band_items.sort();
            gdal_band_items.sort();
            assert_eq!(band_items, gdal_band_items, "{what} band {index} items");
        }
    }

    fn assert_matches_gdalinfo(
        directory: &GeoTiffDirectory,
        gdalinfo: &serde_json::Value,
        what: &str,
    ) {
        let layout = &directory.layout;
        assert_eq!(
            gdalinfo["size"],
            serde_json::json!([layout.width, layout.height]),
            "{what}"
        );
        let gdal_type = match layout.sample_format() {
            SampleFormat::U8 => "Byte",
            SampleFormat::I8 => "Int8",
            SampleFormat::U16 => "UInt16",
            SampleFormat::I16 => "Int16",
            SampleFormat::U32 => "UInt32",
            SampleFormat::I32 => "Int32",
            SampleFormat::F32 => "Float32",
            SampleFormat::F64 => "Float64",
            other => panic!("{what}: {} samples", other.name()),
        };
        for band in gdalinfo["bands"].as_array().unwrap() {
            assert_eq!(band["type"], gdal_type, "{what}");
            assert_eq!(
                layout.nodata(),
                band["noDataValue"].as_f64().map(Nodata::F64),
                "{what}"
            );
        }
        assert_metadata_matches_gdalinfo(directory, gdalinfo, what);

        let point = gdalinfo["metadata"][""]["AREA_OR_POINT"] == "Point";
        assert_eq!(point, directory.geo_keys.short(1025) == Some(2), "{what}");
        let [scale_x, scale_y, _] = directory.model_pixel_scale.expect("ModelPixelScale");
        let &[[raster_i, raster_j, _, model_x, model_y, _]] = directory.model_tiepoints.as_slice()
        else {
            panic!("{what} has one tiepoint");
        };
        // gdal moves a PixelIsPoint origin half a pixel from the centre of the first pixel to its corner
        let shift = if point { 0.5 } else { 0.0 };
        let expected = [
            model_x - (raster_i + shift) * scale_x,
            scale_x,
            0.0,
            model_y + (raster_j + shift) * scale_y,
            0.0,
            -scale_y,
        ];
        let geo_transform = gdalinfo["geoTransform"].as_array().unwrap();
        for (gdal, expected) in geo_transform.iter().zip(expected) {
            let gdal = gdal.as_f64().unwrap();
            // gdalinfo -json prints the geotransform to 16 decimal places
            assert!(
                (gdal - expected).abs() < 1e-12,
                "{what}: gdal {gdal}, read {expected}"
            );
        }
    }

    fn assert_samples_match_libtiff(
        grids: &GeoTiffDirectories<&[u8]>,
        index: usize,
        blocks: &[(BlockPosition, Vec<u8>)],
    ) -> usize {
        let directory = &grids.directories()[index];
        let layout = &directory.layout;
        let (width, height) = (layout.width, layout.height);
        let bands = grids.read_window_typed(index, 0, 0, width, height).unwrap();
        let separate = directory.planar_configuration == 2;
        let strips_per_plane = height.div_ceil(layout.tile_height);
        let mut compared = 0;
        for (position, bytes) in blocks {
            let (row0, column0, block_bands) = match *position {
                BlockPosition::Strip(strip) if separate => (
                    strip % strips_per_plane * layout.tile_height,
                    0,
                    vec![strip / strips_per_plane],
                ),
                BlockPosition::Strip(strip) => {
                    (strip * layout.tile_height, 0, (0..layout.samples).collect())
                }
                BlockPosition::Tile {
                    row,
                    column,
                    sample: Some(sample),
                } => (row, column, vec![sample]),
                BlockPosition::Tile { row, column, .. } => {
                    (row, column, (0..layout.samples).collect())
                }
            };
            for (value_index, value) in bytes.as_chunks::<4>().0.iter().enumerate() {
                let pixel = value_index / block_bands.len();
                let row = row0 + pixel / layout.tile_width;
                let column = column0 + pixel % layout.tile_width;
                if row >= height || column >= width {
                    continue;
                }
                let band = block_bands[value_index % block_bands.len()];
                let TypedSamples::F32(samples) = &bands[band] else {
                    panic!("the proj grid fixtures hold float32 samples");
                };
                let libtiff = f32::from_le_bytes(*value);
                let read = samples[row * width + column];
                assert_eq!(
                    read.to_bits(),
                    libtiff.to_bits(),
                    "ifd {index} band {band} at column {column}, row {row}"
                );
                compared += 1;
            }
        }
        compared
    }

    #[test]
    fn proj_grid_directories_read_as_tiffdump_gdalinfo_and_libtiff_report_them() {
        for grid in [
            "us_noaa_nadcon5_nad83_1997_nad83_2002_prvi",
            "nz_linz_nzgd2000-ka20161114-grid07",
            "us_noaa_nadcon5_nad83_1993_nad83_1997_prvi",
        ] {
            let tif = std::fs::read(fixture_path(&format!("{grid}.tif"))).unwrap();
            let grids = GeoTiffDirectories::open(tif.as_slice()).unwrap();
            let dumped = tiffdump_directories(&fixture_text(&format!("{grid}.tiffdump.txt")));
            let decoded = tiffinfo_blocks(&fixture_text(&format!("{grid}.tiffinfo.txt")));
            assert_eq!(grids.directories().len(), dumped.len(), "{grid}");
            assert!(grids.directories().len() > 1, "{grid} has subgrids");
            let mut compared = 0;
            for (index, directory) in grids.directories().iter().enumerate() {
                let what = format!("{grid} ifd {index}");
                let gdalinfo: serde_json::Value = serde_json::from_str(&fixture_text(&format!(
                    "{grid}.gdalinfo.{}.json",
                    index + 1
                )))
                .unwrap();
                assert_matches_tiffdump(directory, &dumped[index], &what);
                assert_matches_gdalinfo(directory, &gdalinfo, &what);
                if let Some(blocks) = decoded.get(index) {
                    compared += assert_samples_match_libtiff(&grids, index, blocks);
                }
            }
            assert!(compared > 0, "{grid} compared no samples");
        }
    }

    #[test]
    fn proj_subgrids_name_their_parent_grid() {
        let tif = std::fs::read(fixture_path("nz_linz_nzgd2000-ka20161114-grid07.tif")).unwrap();
        let grids = GeoTiffDirectories::open(tif.as_slice()).unwrap();
        let [parent, child] = grids.directories() else {
            panic!("the fixture has two ifds");
        };
        assert!(parent.gdal_metadata_item("grid_name", None).is_some());
        assert_eq!(
            child.gdal_metadata_item("parent_grid_name", None),
            parent.gdal_metadata_item("grid_name", None)
        );
        assert_eq!(parent.gdal_metadata_item("parent_grid_name", None), None);
    }

    #[test]
    fn gdal_metadata_offset_and_scale_roles_read_as_gdalinfo_reports_them() {
        // ca_nrc_HT2_1997_CGG2013a.tif is 2 MB, too large for a fixture
        let xml = fixture_text("ca_nrc_HT2_1997_CGG2013a.gdal_metadata.xml");
        let gdalinfo: serde_json::Value =
            serde_json::from_str(&fixture_text("ca_nrc_HT2_1997_CGG2013a.gdalinfo.json")).unwrap();
        let tiff = transformation_only_tiff(&xml);
        let grids = GeoTiffDirectories::open(tiff.as_slice()).unwrap();
        let directory = &grids.directories()[0];
        assert_metadata_matches_gdalinfo(directory, &gdalinfo, "ca_nrc_HT2_1997_CGG2013a");
        assert!(gdalinfo["bands"][0]["scale"].is_f64());
    }
}
