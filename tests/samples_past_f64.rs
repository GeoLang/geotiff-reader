use geotiff_reader::{CogReader, Complex, Nodata, Sample, SampleFormat, TypedSamples};

const INT64: &[u8] = include_bytes!("fixtures/int64_bigtiff_tiled_deflate_predictor2_nodata.tif");
const UINT64_MASKED: &[u8] =
    include_bytes!("fixtures/uint64_big_endian_band_lzw_predictor2_mask.tif");
const CINT16: &[u8] = include_bytes!("fixtures/cint16_big_endian_deflate_predictor2.tif");
const CINT32: &[u8] = include_bytes!("fixtures/cint32_big_endian_strips.tif");
const CFLOAT32: &[u8] = include_bytes!("fixtures/cfloat32_tiled_zstd_nodata.tif");
const CFLOAT64: &[u8] = include_bytes!("fixtures/cfloat64_big_endian_band_deflate.tif");

const WIDTH: usize = 40;
const HEIGHT: usize = 24;

fn cells<T: Sample>(
    band: usize,
    (first_column, first_row, columns, rows): (usize, usize, usize, usize),
    nodata: Option<T::Nodata>,
    value: impl Fn(u32, u32) -> T,
) -> Vec<T> {
    (first_row..first_row + rows)
        .flat_map(|row| (first_column..first_column + columns).map(move |column| (column, row)))
        .map(|(column, row)| match nodata {
            Some(nodata) if column == 5 => T::of_nodata(nodata),
            _ => {
                let index = (row * WIDTH + column + band * 10_000) as u64;
                let bits = index.wrapping_mul(0x9E37_79B9_7F4A_7C15);
                value((bits >> 32) as u32, bits as u32)
            }
        })
        .collect()
}

fn joined(high: u32, low: u32) -> u64 {
    u64::from(high) << 32 | u64::from(low)
}

#[test]
fn gdal_int64_samples_and_nodata_read_bit_for_bit() {
    let reader = CogReader::open(INT64).unwrap();
    let lowest_odd = i64::MIN + 1;
    for level in reader.levels() {
        assert_eq!(level.sample_format(), SampleFormat::I64);
        assert_eq!(level.nodata(), Some(Nodata::I64(lowest_odd)));
    }
    let window = (3, 10, 30, 14);
    let read = reader.read_window_typed(0, 3, 10, 30, 14).unwrap();
    assert_eq!(read.len(), 2);
    for (band, read) in read.iter().enumerate() {
        let values = cells(band, window, Some(lowest_odd), |high, low| {
            joined(high, low) as i64
        });
        assert!(values.contains(&lowest_odd));
        assert_eq!(
            read,
            &TypedSamples::I64 {
                values,
                nodata: Some(lowest_odd)
            }
        );
    }
    let outside = reader.read_window_typed(0, WIDTH - 1, 0, 2, 1).unwrap();
    let TypedSamples::I64 { values, .. } = &outside[0] else {
        panic!("an i64 band");
    };
    assert_eq!(values[1], lowest_odd);

    assert_eq!(reader.levels().len(), 2);
    let overview = reader.read_window_typed(1, 0, 0, 20, 12).unwrap();
    let TypedSamples::I64 { values, .. } = &overview[1] else {
        panic!("an i64 band");
    };
    let base = cells(1, (0, 0, WIDTH, HEIGHT), Some(lowest_odd), |high, low| {
        joined(high, low) as i64
    });
    assert_eq!(values[20 + 4], base[2 * WIDTH + 8]);
}

#[test]
fn gdal_uint64_samples_under_a_mask_read_with_their_validity() {
    let reader = CogReader::open(UINT64_MASKED).unwrap();
    let err = reader
        .read_window_typed(0, 0, 0, WIDTH, HEIGHT)
        .unwrap_err()
        .to_string();
    assert!(err.contains("u64") && err.contains("mask"), "{err}");
    let read = reader.read_window_masked(0, 0, 0, WIDTH, HEIGHT).unwrap();
    for (band, read) in read.bands.iter().enumerate() {
        let mut values = cells(band, (0, 0, WIDTH, HEIGHT), None, joined);
        values[3 * WIDTH..4 * WIDTH].fill(0);
        let nodata = None;
        assert_eq!(read, &TypedSamples::U64 { values, nodata });
    }
    for (index, valid) in read.valid.iter().enumerate() {
        assert_eq!(*valid, index / WIDTH != 3);
    }
}

#[test]
fn gdal_complex_samples_read_bit_for_bit() {
    let whole = (0, 0, WIDTH, HEIGHT);
    let read = |tiff: &'static [u8]| {
        let reader = CogReader::open(tiff).unwrap();
        reader.read_window_typed(0, 0, 0, WIDTH, HEIGHT).unwrap()
    };
    for band in 0..2 {
        let values = cells(band, whole, None, |high, low| Complex {
            real: high as i16,
            imaginary: low as i16,
        });
        let nodata = None;
        assert_eq!(read(CINT16)[band], TypedSamples::CI16 { values, nodata });

        let values = cells(band, whole, None, |high, low| Complex {
            real: high as i32,
            imaginary: low as i32,
        });
        assert_eq!(read(CINT32)[band], TypedSamples::CI32 { values, nodata });

        let values = cells(band, whole, None, |high, low| Complex {
            real: f64::from(high) / 3.0,
            imaginary: f64::from(low) / 7.0,
        });
        assert_eq!(read(CFLOAT64)[band], TypedSamples::CF64 { values, nodata });

        let nodata = Some(-9999.0);
        let values = cells(band, whole, nodata, |high, low| Complex {
            real: high as f32,
            imaginary: low as f32,
        });
        assert_eq!(read(CFLOAT32)[band], TypedSamples::CF32 { values, nodata });
    }
}

#[test]
fn f64_reads_of_samples_past_f64_name_the_format() {
    for (tiff, format) in [(INT64, "i64"), (UINT64_MASKED, "u64"), (CINT32, "ci32")] {
        let reader = CogReader::open(tiff).unwrap();
        let err = reader
            .read_window_bands(0, 0, 0, 1, 1)
            .unwrap_err()
            .to_string();
        assert!(err.contains(format), "{err}");
    }
}

#[test]
fn nodata_text_of_64_bit_integers_takes_a_zero_fraction() {
    let int64 = |text: &str| Nodata::parse(SampleFormat::I64, text);
    assert_eq!(int64("-9999.0"), Some(Nodata::I64(-9999)));
    let past_f64 = (1 << 53) + 1;
    assert_eq!(
        int64(&format!("{past_f64}.00")),
        Some(Nodata::I64(past_f64))
    );
    assert_eq!(int64("-9999.5"), None);
    assert_eq!(int64("nan"), None);
    let uint64 = Nodata::parse(SampleFormat::U64, "9999.0");
    assert_eq!(uint64, Some(Nodata::U64(9999)));
}
