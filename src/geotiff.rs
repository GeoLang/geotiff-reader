use crate::Error;
use std::fmt;
use std::io;
use std::ops::RangeInclusive;

#[derive(Debug, Clone)]
pub struct GeoTiffMetadata {
    pub origin_x: f64,
    pub origin_y: f64,
    pub pixel_width: f64,
    pub pixel_height: f64,
    pub geo_keys: GeoKeyDirectory,
}

pub const GT_MODEL_TYPE_KEY: u16 = 1024;
pub const GT_RASTER_TYPE_KEY: u16 = 1025;
pub const GEODETIC_CRS_KEY: u16 = 2048;
pub const PROJECTED_CRS_KEY: u16 = 3072;
pub const MODEL_TYPE_PROJECTED: u16 = 1;
pub const MODEL_TYPE_GEOGRAPHIC: u16 = 2;
pub const RASTER_PIXEL_IS_AREA: u16 = 1;
pub const RASTER_PIXEL_IS_POINT: u16 = 2;
pub const KEY_VALUE_USER_DEFINED: u16 = 32767;
pub const GEO_DOUBLE_PARAMS_TAG: u16 = 34736;
pub const GEO_ASCII_PARAMS_TAG: u16 = 34737;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ByteOrder {
    Little,
    Big,
}

impl ByteOrder {
    pub(crate) fn of_tiff(header: &[u8]) -> Result<Self, Error> {
        match &header[..2] {
            b"II" => Ok(ByteOrder::Little),
            b"MM" => Ok(ByteOrder::Big),
            _ => Err(Error::Format(
                "not a tiff, the header starts with neither II nor MM".into(),
            )),
        }
    }

    pub(crate) fn unsigned(self, bytes: &[u8]) -> u64 {
        let append = |value: u64, byte: &u8| (value << 8) | u64::from(*byte);
        match self {
            ByteOrder::Little => bytes.iter().rev().fold(0, append),
            ByteOrder::Big => bytes.iter().fold(0, append),
        }
    }

    pub(crate) fn double(self, bytes: &[u8]) -> f64 {
        f64::from_bits(self.unsigned(&bytes[..8]))
    }

    pub(crate) fn swap_to_little_endian(self, raw: &mut [u8], sample_bytes: usize) {
        if self == ByteOrder::Little {
            return;
        }
        for sample in raw.chunks_exact_mut(sample_bytes) {
            sample.reverse();
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum GeoKeyValue {
    Short(u16),
    Doubles(Vec<f64>),
    Ascii(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct GeoKey {
    pub id: u16,
    pub value: GeoKeyValue,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GeoKeyDirectory {
    pub keys: Vec<GeoKey>,
}

impl GeoKeyDirectory {
    pub fn geographic(code: u16) -> Self {
        Self::model_and_crs(MODEL_TYPE_GEOGRAPHIC, GEODETIC_CRS_KEY, code)
    }

    pub fn projected(code: u16) -> Self {
        Self::model_and_crs(MODEL_TYPE_PROJECTED, PROJECTED_CRS_KEY, code)
    }

    fn model_and_crs(model_type: u16, crs_key: u16, code: u16) -> Self {
        let short = |id, value| GeoKey {
            id,
            value: GeoKeyValue::Short(value),
        };
        Self {
            keys: vec![short(GT_MODEL_TYPE_KEY, model_type), short(crs_key, code)],
        }
    }

    pub fn epsg(&self) -> Option<u16> {
        let projected = self.short(GT_MODEL_TYPE_KEY) == Some(MODEL_TYPE_PROJECTED)
            || self.short(PROJECTED_CRS_KEY).is_some();
        let crs_key = if projected {
            PROJECTED_CRS_KEY
        } else {
            GEODETIC_CRS_KEY
        };
        // geotiff 0 is undefined, 32767 user-defined and 32768 up private, none an epsg code
        self.short(crs_key)
            .filter(|&code| (1..KEY_VALUE_USER_DEFINED).contains(&code))
    }

    pub fn short(&self, id: u16) -> Option<u16> {
        self.keys
            .iter()
            .find(|key| key.id == id)
            .and_then(|key| match key.value {
                GeoKeyValue::Short(value) => Some(value),
                _ => None,
            })
    }

    pub(crate) fn read(
        byte_order: ByteOrder,
        directory: &[u8],
        doubles: &[u8],
        ascii: &[u8],
    ) -> Result<Self, Error> {
        if directory.is_empty() {
            return Ok(Self::default());
        }
        let shorts: Vec<u16> = directory
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| byte_order.unsigned(pair) as u16)
            .collect();
        let key_count = *shorts.get(3).ok_or_else(|| {
            Error::Format("GeoKeyDirectory is shorter than its four-short header".into())
        })? as usize;
        let entries = shorts.get(4..4 + key_count * 4).ok_or_else(|| {
            Error::Unsupported(format!(
                "GeoKeyDirectory lists {key_count} keys in {} shorts",
                shorts.len()
            ))
        })?;
        let keys = entries
            .as_chunks::<4>().0.iter()
            .map(|entry| {
                let (id, location, count, offset) = (entry[0], entry[1], entry[2], entry[3]);
                let outside = |tag: &str| {
                    Error::Unsupported(format!(
                        "geokey {id} points at {count} values from {offset} past the end of {tag}"
                    ))
                };
                let value = match location {
                    0 => GeoKeyValue::Short(offset),
                    GEO_DOUBLE_PARAMS_TAG => {
                        let start = usize::from(offset) * 8;
                        let bytes = doubles
                            .get(start..start + usize::from(count) * 8)
                            .ok_or_else(|| outside("GeoDoubleParams"))?;
                        GeoKeyValue::Doubles(
                            bytes.as_chunks::<8>().0.iter().map(|b| byte_order.double(b)).collect(),
                        )
                    }
                    GEO_ASCII_PARAMS_TAG => {
                        let start = usize::from(offset);
                        let bytes = ascii
                            .get(start..start + usize::from(count))
                            .ok_or_else(|| outside("GeoAsciiParams"))?;
                        // libgeotiff accepts a last value that ends at the tag's nul instead of a pipe
                        let text = bytes
                            .strip_suffix(b"|")
                            .or_else(|| bytes.strip_suffix(b"\0"))
                            .unwrap_or(bytes);
                        GeoKeyValue::Ascii(text.iter().map(|&b| char::from(b)).collect())
                    }
                    other => {
                        return Err(Error::Unsupported(format!(
                            "geokey {id} is stored in tiff tag {other}, and geotiff-reader reads geokeys \
                             stored in the directory, GeoDoubleParams and GeoAsciiParams"
                        )));
                    }
                };
                Ok(GeoKey { id, value })
            })
            .collect::<Result<Vec<GeoKey>, Error>>()?;
        Ok(Self { keys })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleFormat {
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    F32,
    F64,
    I64,
    U64,
    CI16,
    CI32,
    CF32,
    CF64,
}

impl SampleFormat {
    pub const ALL: [SampleFormat; 14] = [
        SampleFormat::U8,
        SampleFormat::I8,
        SampleFormat::U16,
        SampleFormat::I16,
        SampleFormat::U32,
        SampleFormat::I32,
        SampleFormat::F32,
        SampleFormat::F64,
        SampleFormat::I64,
        SampleFormat::U64,
        SampleFormat::CI16,
        SampleFormat::CI32,
        SampleFormat::CF32,
        SampleFormat::CF64,
    ];

    pub fn bits(self) -> u16 {
        match self {
            SampleFormat::U8 | SampleFormat::I8 => 8,
            SampleFormat::U16 | SampleFormat::I16 => 16,
            SampleFormat::U32 | SampleFormat::I32 | SampleFormat::F32 | SampleFormat::CI16 => 32,
            SampleFormat::F64
            | SampleFormat::I64
            | SampleFormat::U64
            | SampleFormat::CI32
            | SampleFormat::CF32 => 64,
            SampleFormat::CF64 => 128,
        }
    }

    pub fn bytes(self) -> u32 {
        u32::from(self.bits()) / 8
    }

    pub fn tag_value(self) -> u16 {
        match self {
            SampleFormat::U8 | SampleFormat::U16 | SampleFormat::U32 | SampleFormat::U64 => 1,
            SampleFormat::I8 | SampleFormat::I16 | SampleFormat::I32 | SampleFormat::I64 => 2,
            SampleFormat::F32 | SampleFormat::F64 => 3,
            SampleFormat::CI16 | SampleFormat::CI32 => 5,
            SampleFormat::CF32 | SampleFormat::CF64 => 6,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            SampleFormat::U8 => "u8",
            SampleFormat::I8 => "i8",
            SampleFormat::U16 => "u16",
            SampleFormat::I16 => "i16",
            SampleFormat::U32 => "u32",
            SampleFormat::I32 => "i32",
            SampleFormat::F32 => "f32",
            SampleFormat::F64 => "f64",
            SampleFormat::I64 => "i64",
            SampleFormat::U64 => "u64",
            SampleFormat::CI16 => "ci16",
            SampleFormat::CI32 => "ci32",
            SampleFormat::CF32 => "cf32",
            SampleFormat::CF64 => "cf64",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.name() == name)
    }

    pub fn from_tiff(bits: u16, tag_value: u16) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|f| f.bits() == bits && f.tag_value() == tag_value)
    }

    pub fn integer_range(self) -> Option<RangeInclusive<i128>> {
        match self {
            SampleFormat::U8 => Some(0..=u8::MAX.into()),
            SampleFormat::I8 => Some(i8::MIN.into()..=i8::MAX.into()),
            SampleFormat::U16 => Some(0..=u16::MAX.into()),
            SampleFormat::I16 => Some(i16::MIN.into()..=i16::MAX.into()),
            SampleFormat::U32 => Some(0..=u32::MAX.into()),
            SampleFormat::I32 => Some(i32::MIN.into()..=i32::MAX.into()),
            SampleFormat::I64 => Some(i64::MIN.into()..=i64::MAX.into()),
            SampleFormat::U64 => Some(0..=u64::MAX.into()),
            SampleFormat::F32
            | SampleFormat::F64
            | SampleFormat::CI16
            | SampleFormat::CI32
            | SampleFormat::CF32
            | SampleFormat::CF64 => None,
        }
    }

    pub fn is_float(self) -> bool {
        matches!(self, SampleFormat::F32 | SampleFormat::F64)
    }

    pub fn fits_f64(self) -> bool {
        match self {
            SampleFormat::U8
            | SampleFormat::I8
            | SampleFormat::U16
            | SampleFormat::I16
            | SampleFormat::U32
            | SampleFormat::I32
            | SampleFormat::F32
            | SampleFormat::F64 => true,
            SampleFormat::I64
            | SampleFormat::U64
            | SampleFormat::CI16
            | SampleFormat::CI32
            | SampleFormat::CF32
            | SampleFormat::CF64 => false,
        }
    }

    pub fn is_complex(self) -> bool {
        matches!(
            self,
            SampleFormat::CI16 | SampleFormat::CI32 | SampleFormat::CF32 | SampleFormat::CF64
        )
    }

    fn not_f64(self) -> Error {
        Error::InvalidInput(format!("{} samples do not fit an f64", self.name()))
    }

    pub fn encode(self, value: f64, out: &mut Vec<u8>) -> Result<(), Error> {
        // rust float to integer casts saturate at the type's range and send NaN to 0
        match self {
            SampleFormat::U8 => (value.round() as u8).push_le(out),
            SampleFormat::I8 => (value.round() as i8).push_le(out),
            SampleFormat::U16 => (value.round() as u16).push_le(out),
            SampleFormat::I16 => (value.round() as i16).push_le(out),
            SampleFormat::U32 => (value.round() as u32).push_le(out),
            SampleFormat::I32 => (value.round() as i32).push_le(out),
            SampleFormat::F32 => (value as f32).push_le(out),
            SampleFormat::F64 => value.push_le(out),
            SampleFormat::I64
            | SampleFormat::U64
            | SampleFormat::CI16
            | SampleFormat::CI32
            | SampleFormat::CF32
            | SampleFormat::CF64 => return Err(self.not_f64()),
        }
        Ok(())
    }

    pub fn decode(self, bytes: &[u8]) -> Result<f64, Error> {
        Ok(match self {
            SampleFormat::U8 => u8::from_le_slice(bytes).to_f64(),
            SampleFormat::I8 => i8::from_le_slice(bytes).to_f64(),
            SampleFormat::U16 => u16::from_le_slice(bytes).to_f64(),
            SampleFormat::I16 => i16::from_le_slice(bytes).to_f64(),
            SampleFormat::U32 => u32::from_le_slice(bytes).to_f64(),
            SampleFormat::I32 => i32::from_le_slice(bytes).to_f64(),
            SampleFormat::F32 => f32::from_le_slice(bytes).to_f64(),
            SampleFormat::F64 => f64::from_le_slice(bytes),
            SampleFormat::I64
            | SampleFormat::U64
            | SampleFormat::CI16
            | SampleFormat::CI32
            | SampleFormat::CF32
            | SampleFormat::CF64 => return Err(self.not_f64()),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Complex<T> {
    pub real: T,
    pub imaginary: T,
}

#[derive(Debug, Clone, Copy)]
pub enum Nodata {
    F64(f64),
    I64(i64),
    U64(u64),
}

impl PartialEq for Nodata {
    fn eq(&self, other: &Nodata) -> bool {
        match (*self, *other) {
            (Nodata::F64(a), Nodata::F64(b)) => a == b || (a.is_nan() && b.is_nan()),
            (Nodata::I64(a), Nodata::I64(b)) => a == b,
            (Nodata::U64(a), Nodata::U64(b)) => a == b,
            _ => false,
        }
    }
}

impl Nodata {
    pub fn parse(format: SampleFormat, text: &str) -> Option<Nodata> {
        let text = text.trim();
        // gdal reads GDAL_NODATA "-9999.0" of an Int64 tiff as -9999
        let integer = text
            .split_once('.')
            .filter(|(_, fraction)| fraction.bytes().all(|digit| digit == b'0'))
            .map_or(text, |(integer, _)| integer);
        match format {
            SampleFormat::I64 => integer.parse().ok().map(Nodata::I64),
            SampleFormat::U64 => integer.parse().ok().map(Nodata::U64),
            // gdal GTiffDataset narrows GDAL_NODATA to float on 32 bit float bands, as grids.cpp GTiffGrid does
            SampleFormat::F32 => text
                .parse::<f64>()
                .ok()
                .map(|value| Nodata::F64(f64::from(value as f32))),
            _ => text.parse().ok().map(Nodata::F64),
        }
    }

    pub fn f64(self) -> Option<f64> {
        match self {
            Nodata::F64(value) => Some(value),
            Nodata::I64(_) | Nodata::U64(_) => None,
        }
    }
}

macro_rules! impl_from_nodata {
    ($($sample:ty => $variant:ident),*) => {$(
        impl From<$sample> for Nodata {
            fn from(value: $sample) -> Self {
                Nodata::$variant(value.into())
            }
        }
    )*};
}

impl_from_nodata!(
    u8 => F64, i8 => F64, u16 => F64, i16 => F64, u32 => F64, i32 => F64, f64 => F64,
    i64 => I64, u64 => U64
);

impl fmt::Display for Nodata {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // gdal spells a non-finite GDAL_NODATA in lowercase
            Nodata::F64(value) if value.is_nan() => formatter.write_str("nan"),
            Nodata::F64(value) => write!(formatter, "{value}"),
            Nodata::I64(value) => write!(formatter, "{value}"),
            Nodata::U64(value) => write!(formatter, "{value}"),
        }
    }
}

pub trait Sample: Copy + PartialEq {
    type Nodata: Sample;
    const FORMAT: SampleFormat;
    const ZERO: Self;
    const ABSENT_WITHOUT_NODATA: Self;
    fn from_le_slice(bytes: &[u8]) -> Self;
    fn push_le(self, out: &mut Vec<u8>);
    fn nodata(declared: Nodata) -> Option<Self::Nodata>;
    fn of_nodata(nodata: Self::Nodata) -> Self;
    fn is_nodata(self, nodata: Self::Nodata) -> bool;
}

pub trait F64Sample: Sample<Nodata = Self> {
    fn from_f64(value: f64) -> Self;
    fn to_f64(self) -> f64;
}

macro_rules! impl_sample {
    ($($sample:ident => $format:ident, $absent:expr, $nodata:expr, $is_nodata:expr;)*) => {$(
        impl Sample for $sample {
            type Nodata = $sample;
            const FORMAT: SampleFormat = SampleFormat::$format;
            const ZERO: Self = 0 as $sample;
            const ABSENT_WITHOUT_NODATA: Self = $absent;

            fn from_le_slice(bytes: &[u8]) -> Self {
                Self::from_le_bytes(bytes[..size_of::<Self>()].try_into().unwrap())
            }

            fn push_le(self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.to_le_bytes());
            }

            fn nodata(declared: Nodata) -> Option<Self> {
                $nodata(declared)
            }

            fn of_nodata(nodata: Self) -> Self {
                nodata
            }

            fn is_nodata(self, nodata: Self) -> bool {
                $is_nodata(self, nodata)
            }
        }
    )*};
}

fn whole_nodata<T: F64Sample>(declared: Nodata) -> Option<T> {
    let value = declared.f64()?;
    let nodata = T::from_f64(value);
    (nodata.to_f64() == value).then_some(nodata)
}

impl_sample! {
    u8 => U8, 0, whole_nodata, |value, nodata| value == nodata;
    i8 => I8, 0, whole_nodata, |value, nodata| value == nodata;
    u16 => U16, 0, whole_nodata, |value, nodata| value == nodata;
    i16 => I16, 0, whole_nodata, |value, nodata| value == nodata;
    u32 => U32, 0, whole_nodata, |value, nodata| value == nodata;
    i32 => I32, 0, whole_nodata, |value, nodata| value == nodata;
    f32 => F32, f32::NAN, |declared: Nodata| {
        let value = declared.f64()?;
        let nodata = value as f32;
        (value.is_nan() || f64::from(nodata) == value).then_some(nodata)
    }, |value: f32, nodata: f32| value == nodata || (value.is_nan() && nodata.is_nan());
    f64 => F64, f64::NAN, Nodata::f64,
        |value: f64, nodata: f64| value == nodata || (value.is_nan() && nodata.is_nan());
    i64 => I64, 0, |declared| match declared {
        Nodata::I64(value) => Some(value),
        Nodata::F64(_) | Nodata::U64(_) => None,
    }, |value, nodata| value == nodata;
    u64 => U64, 0, |declared| match declared {
        Nodata::U64(value) => Some(value),
        Nodata::F64(_) | Nodata::I64(_) => None,
    }, |value, nodata| value == nodata;
}

macro_rules! impl_f64_sample {
    ($($sample:ty),*) => {$(
        impl F64Sample for $sample {
            fn from_f64(value: f64) -> Self {
                // rust float to integer casts saturate at the type's range and send NaN to 0
                value as Self
            }

            fn to_f64(self) -> f64 {
                f64::from(self)
            }
        }
    )*};
}

impl_f64_sample!(u8, i8, u16, i16, u32, i32, f32, f64);

macro_rules! impl_complex_sample {
    ($($component:ty => $format:ident, $real_is_nodata:expr;)*) => {$(
        impl Sample for Complex<$component> {
            // gdal compares the nodata of a complex band, a double, with the real part
            type Nodata = f64;
            const FORMAT: SampleFormat = SampleFormat::$format;
            const ZERO: Self = Complex {
                real: 0 as $component,
                imaginary: 0 as $component,
            };
            const ABSENT_WITHOUT_NODATA: Self = Self::ZERO;

            fn from_le_slice(bytes: &[u8]) -> Self {
                Complex {
                    real: <$component>::from_le_slice(bytes),
                    imaginary: <$component>::from_le_slice(&bytes[size_of::<$component>()..]),
                }
            }

            fn push_le(self, out: &mut Vec<u8>) {
                self.real.push_le(out);
                self.imaginary.push_le(out);
            }

            fn nodata(declared: Nodata) -> Option<f64> {
                declared.f64()
            }

            fn of_nodata(nodata: f64) -> Self {
                Complex {
                    real: nodata as $component,
                    ..Self::ZERO
                }
            }

            fn is_nodata(self, nodata: f64) -> bool {
                $real_is_nodata(self.real, nodata)
            }
        }
    )*};
}

impl_complex_sample! {
    i16 => CI16, |real: i16, nodata| f64::from(real) == nodata;
    i32 => CI32, |real: i32, nodata| f64::from(real) == nodata;
    f32 => CF32, |real: f32, nodata: f64| real.is_nodata(nodata as f32);
    f64 => CF64, f64::is_nodata;
}

pub fn sample_nodata<T: Sample>(declared: Option<Nodata>) -> Result<Option<T::Nodata>, Error> {
    declared
        .map(|declared| {
            T::nodata(declared).ok_or_else(|| {
                Error::InvalidInput(format!(
                    "nodata {declared} is not exactly representable as {}",
                    T::FORMAT.name()
                ))
            })
        })
        .transpose()
}

pub fn check_nodata(format: SampleFormat, nodata: Option<Nodata>) -> Result<(), Error> {
    match format {
        SampleFormat::U8 => sample_nodata::<u8>(nodata).map(drop),
        SampleFormat::I8 => sample_nodata::<i8>(nodata).map(drop),
        SampleFormat::U16 => sample_nodata::<u16>(nodata).map(drop),
        SampleFormat::I16 => sample_nodata::<i16>(nodata).map(drop),
        SampleFormat::U32 => sample_nodata::<u32>(nodata).map(drop),
        SampleFormat::I32 => sample_nodata::<i32>(nodata).map(drop),
        SampleFormat::F32 => sample_nodata::<f32>(nodata).map(drop),
        SampleFormat::F64 => sample_nodata::<f64>(nodata).map(drop),
        SampleFormat::I64 => sample_nodata::<i64>(nodata).map(drop),
        SampleFormat::U64 => sample_nodata::<u64>(nodata).map(drop),
        SampleFormat::CI16 => sample_nodata::<Complex<i16>>(nodata).map(drop),
        SampleFormat::CI32 => sample_nodata::<Complex<i32>>(nodata).map(drop),
        SampleFormat::CF32 => sample_nodata::<Complex<f32>>(nodata).map(drop),
        SampleFormat::CF64 => sample_nodata::<Complex<f64>>(nodata).map(drop),
    }
}

#[derive(Debug, Clone)]
pub struct GeoTiffBands {
    pub width: usize,
    pub height: usize,
    pub bands: Vec<Vec<f64>>,
    pub meta: GeoTiffMetadata,
}

pub fn read_geotiff_bands(data: &[u8]) -> Result<GeoTiffBands, Error> {
    let (byte_order, ifd_offset) = first_ifd(data)?;
    let num_entries = read_u16_at(byte_order, data, ifd_offset) as usize;
    if ifd_offset + 2 + num_entries * 12 > data.len() {
        return Err(Error::Format("truncated IFD".into()));
    }

    let mut width = 0u32;
    let mut height = 0u32;
    let mut samples = 1u32;
    let mut planar = 1u16;
    let mut compression = 0u16;
    let mut rows_per_strip = 0u32;
    let mut strip_offsets: Vec<u32> = Vec::new();
    let mut bits_per_sample: Vec<u16> = Vec::new();
    let mut sample_formats: Vec<u16> = Vec::new();
    let mut tiepoint_offset = 0u32;
    let mut pixel_scale_offset = 0u32;
    let mut geo_keys_offset = 0u32;
    let mut geo_keys_count = 0u32;
    let mut geo_doubles_offset = 0u32;
    let mut geo_doubles_count = 0u32;
    let mut geo_ascii_offset = 0u32;
    let mut geo_ascii_count = 0u32;

    for i in 0..num_entries {
        let entry_off = ifd_offset + 2 + i * 12;
        let tag = read_u16_at(byte_order, data, entry_off);
        let kind = read_u16_at(byte_order, data, entry_off + 2);
        let count = read_u32_at(byte_order, data, entry_off + 4);
        // tiff left-justifies a single SHORT in the 4 byte value field
        let value = if kind == 3 && count == 1 {
            u32::from(read_u16_at(byte_order, data, entry_off + 8))
        } else {
            read_u32_at(byte_order, data, entry_off + 8)
        };

        match tag {
            256 => width = value,
            257 => height = value,
            258 => bits_per_sample = read_shorts(byte_order, data, entry_off)?,
            259 => compression = (value & 0xffff) as u16,
            273 => strip_offsets = read_offset_array(byte_order, data, entry_off)?,
            277 => samples = value,
            278 => rows_per_strip = value,
            284 => planar = value as u16,
            339 => sample_formats = read_shorts(byte_order, data, entry_off)?,
            33550 => pixel_scale_offset = value,
            33922 => tiepoint_offset = value,
            34735 => {
                geo_keys_count = count;
                geo_keys_offset = value;
            }
            GEO_DOUBLE_PARAMS_TAG => {
                geo_doubles_count = count;
                geo_doubles_offset = value;
            }
            GEO_ASCII_PARAMS_TAG => {
                geo_ascii_count = count;
                // tiff stores an ascii value of four bytes or fewer in the entry itself
                geo_ascii_offset = if count <= 4 {
                    (entry_off + 8) as u32
                } else {
                    value
                };
            }
            _ => {}
        }
    }

    if width == 0 || height == 0 {
        return Err(Error::Format("missing width/height".into()));
    }
    if samples == 0 {
        return Err(Error::Format("SamplesPerPixel is 0".into()));
    }
    if compression != 1 {
        return Err(Error::Format(
            "only uncompressed (Compression=1) GeoTIFF is supported".into(),
        ));
    }
    if planar != 1 {
        return Err(Error::Format(
            "only pixel-interleaved (PlanarConfiguration 1) files supported".into(),
        ));
    }
    if pixel_scale_offset == 0 || tiepoint_offset == 0 {
        return Err(Error::Format("missing georeferencing tags".into()));
    }
    if strip_offsets.is_empty() {
        return Err(Error::Format("missing StripOffsets".into()));
    }

    // BitsPerSample and SampleFormat may be absent (defaults 1 and unsigned int)
    let bits = *bits_per_sample.first().unwrap_or(&1);
    let sample_format = *sample_formats.first().unwrap_or(&1);
    if bits_per_sample.iter().any(|&b| b != bits)
        || sample_formats.iter().any(|&f| f != sample_format)
    {
        return Err(Error::Format("mixed sample types not supported".into()));
    }
    let Some(format) = SampleFormat::from_tiff(bits, sample_format) else {
        return Err(Error::Format(format!(
            "unsupported sample layout: {bits} bits, format {sample_format}"
        )));
    };

    let rows_per_strip = if rows_per_strip == 0 || rows_per_strip == u32::MAX {
        height
    } else {
        rows_per_strip
    };
    let n_strips = (height as usize).div_ceil(rows_per_strip as usize);
    if strip_offsets.len() != n_strips {
        return Err(Error::Format(format!(
            "expected {n_strips} strips, found {}",
            strip_offsets.len()
        )));
    }

    let sample_bytes = format.bytes() as usize;
    let pixels = width as usize * height as usize;
    let mut band_values: Vec<Vec<f64>> = (0..samples as usize).map(|_| vec![0.0; pixels]).collect();

    for (strip_i, &strip_off) in strip_offsets.iter().enumerate() {
        let row0 = strip_i * rows_per_strip as usize;
        let rows = (rows_per_strip as usize).min(height as usize - row0);
        let strip_pixels = rows * width as usize;
        let strip_bytes = strip_pixels * samples as usize * sample_bytes;
        let base = strip_off as usize;
        if base + strip_bytes > data.len() {
            return Err(Error::Format("truncated strip data".into()));
        }
        let mut strip = data[base..base + strip_bytes].to_vec();
        byte_order.swap_to_little_endian(&mut strip, sample_bytes);
        for pixel in 0..strip_pixels {
            let dest = row0 * width as usize + pixel;
            for (band, values) in band_values.iter_mut().enumerate() {
                let off = (pixel * samples as usize + band) * sample_bytes;
                values[dest] = format.decode(&strip[off..])?;
            }
        }
    }

    let tag_bytes = |offset: u32, len: usize| {
        data.get(offset as usize..offset as usize + len)
            .ok_or_else(|| Error::Format("georeferencing tag outside file".into()))
    };
    let geo_keys = GeoKeyDirectory::read(
        byte_order,
        tag_bytes(geo_keys_offset, geo_keys_count as usize * 2)?,
        tag_bytes(geo_doubles_offset, geo_doubles_count as usize * 8)?,
        tag_bytes(geo_ascii_offset, geo_ascii_count as usize)?,
    )?;
    let meta = geo_metadata(
        byte_order,
        tag_bytes(pixel_scale_offset, 24)?,
        tag_bytes(tiepoint_offset, 48)?,
        geo_keys,
    );

    Ok(GeoTiffBands {
        width: width as usize,
        height: height as usize,
        bands: band_values,
        meta,
    })
}

fn first_ifd(data: &[u8]) -> Result<(ByteOrder, usize), Error> {
    if data.len() < 8 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "file too small").into());
    }

    let byte_order = ByteOrder::of_tiff(data)?;

    let magic = read_u16_at(byte_order, data, 2);
    if magic != 42 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not a TIFF file").into());
    }

    let ifd_offset = read_u32_at(byte_order, data, 4) as usize;
    if ifd_offset + 2 > data.len() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid IFD offset").into());
    }
    Ok((byte_order, ifd_offset))
}

pub(crate) fn geo_metadata(
    byte_order: ByteOrder,
    pixel_scale: &[u8],
    tiepoint: &[u8],
    geo_keys: GeoKeyDirectory,
) -> GeoTiffMetadata {
    let double_at = |values: &[u8], offset: usize| byte_order.double(&values[offset..]);
    let pixel_width = double_at(pixel_scale, 0);
    let pixel_height = double_at(pixel_scale, 8);
    // geotiff ModelTiepoint is raster I, J, K followed by model X, Y, Z
    let mut origin_x = double_at(tiepoint, 24) - double_at(tiepoint, 0) * pixel_width;
    let mut origin_y = double_at(tiepoint, 32) + double_at(tiepoint, 8) * pixel_height;

    if geo_keys.short(GT_RASTER_TYPE_KEY) == Some(RASTER_PIXEL_IS_POINT) {
        // geotiff RasterPixelIsPoint puts the tiepoint on the center of its pixel
        origin_x -= pixel_width / 2.0;
        origin_y += pixel_height / 2.0;
    }

    GeoTiffMetadata {
        origin_x,
        origin_y,
        pixel_width,
        pixel_height,
        geo_keys: pixel_is_area_keys(geo_keys),
    }
}

pub(crate) fn pixel_is_area_keys(mut geo_keys: GeoKeyDirectory) -> GeoKeyDirectory {
    // writers put the tiepoint on the pixel corner, so a kept PixelIsPoint shifts the copy half a pixel
    for key in &mut geo_keys.keys {
        if key.id == GT_RASTER_TYPE_KEY {
            key.value = GeoKeyValue::Short(RASTER_PIXEL_IS_AREA);
        }
    }
    geo_keys
}

fn read_shorts(byte_order: ByteOrder, data: &[u8], entry_off: usize) -> Result<Vec<u16>, Error> {
    let count = read_u32_at(byte_order, data, entry_off + 4) as usize;
    let offset = if count <= 2 {
        entry_off + 8
    } else {
        read_u32_at(byte_order, data, entry_off + 8) as usize
    };
    if offset + count * 2 > data.len() {
        return Err(Error::Format("SHORT array outside file".into()));
    }
    Ok((0..count)
        .map(|i| read_u16_at(byte_order, data, offset + i * 2))
        .collect())
}

fn read_offset_array(
    byte_order: ByteOrder,
    data: &[u8],
    entry_off: usize,
) -> Result<Vec<u32>, Error> {
    let typ = read_u16_at(byte_order, data, entry_off + 2);
    let count = read_u32_at(byte_order, data, entry_off + 4) as usize;
    if count == 0 {
        return Ok(Vec::new());
    }
    let elem_size: usize = match typ {
        3 => 2,
        4 => 4,
        _ => {
            return Err(Error::Format(format!(
                "unsupported offset array type {typ}"
            )));
        }
    };
    let inline_n = 4 / elem_size;
    let offset = if count <= inline_n {
        entry_off + 8
    } else {
        read_u32_at(byte_order, data, entry_off + 8) as usize
    };
    if offset + count * elem_size > data.len() {
        return Err(Error::Format("offset array outside file".into()));
    }
    Ok((0..count)
        .map(|i| {
            let at = offset + i * elem_size;
            byte_order.unsigned(&data[at..at + elem_size]) as u32
        })
        .collect())
}

fn read_u16_at(byte_order: ByteOrder, data: &[u8], offset: usize) -> u16 {
    byte_order.unsigned(&data[offset..offset + 2]) as u16
}

fn read_u32_at(byte_order: ByteOrder, data: &[u8], offset: usize) -> u32 {
    byte_order.unsigned(&data[offset..offset + 4]) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_format_names_and_tiff_pairs_agree() {
        for format in SampleFormat::ALL {
            assert_eq!(SampleFormat::from_name(format.name()), Some(format));
            assert_eq!(
                SampleFormat::from_tiff(format.bits(), format.tag_value()),
                Some(format)
            );
        }
        assert_eq!(SampleFormat::from_name("float64"), None);
        assert_eq!(SampleFormat::from_tiff(24, 1), None);
    }

    #[test]
    fn epsg_is_the_projected_code_and_only_then_the_geodetic_one() {
        let short = |id, value| GeoKey {
            id,
            value: GeoKeyValue::Short(value),
        };
        let epsg = |keys: Vec<GeoKey>| GeoKeyDirectory { keys }.epsg();
        assert_eq!(epsg(vec![short(1024, 1), short(3072, 32632)]), Some(32632));
        assert_eq!(epsg(vec![short(1024, 2), short(2048, 4326)]), Some(4326));
        assert_eq!(epsg(vec![short(1024, 3), short(2048, 4978)]), Some(4978));
        assert_eq!(epsg(vec![short(1024, 1), short(2048, 4326)]), None);
        assert_eq!(epsg(vec![short(2048, 4326), short(3072, 32767)]), None);
        assert_eq!(epsg(vec![short(1024, 2), short(2048, 32767)]), None);
        assert_eq!(epsg(vec![short(1024, 2), short(2048, 0)]), None);
        assert_eq!(epsg(vec![short(1024, 2), short(2048, 40000)]), None);
        assert_eq!(epsg(Vec::new()), None);
        assert_eq!(GeoKeyDirectory::projected(3857).epsg(), Some(3857));
        assert_eq!(GeoKeyDirectory::geographic(4258).epsg(), Some(4258));
    }

    #[test]
    fn the_caller_states_the_kind_whatever_range_the_code_is_in() {
        let short = |id, value| GeoKey {
            id,
            value: GeoKeyValue::Short(value),
        };
        // epsg 7844 is GDA2020 geographic, 4087 is WGS 84 / World Equidistant Cylindrical
        assert_eq!(
            GeoKeyDirectory::geographic(7844).keys,
            vec![short(1024, 2), short(2048, 7844)]
        );
        assert_eq!(
            GeoKeyDirectory::projected(4087).keys,
            vec![short(1024, 1), short(3072, 4087)]
        );
    }
}
