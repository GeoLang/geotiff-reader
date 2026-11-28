use geotiff_reader::{CogReader, GeoKey, GeoKeyDirectory, GeoKeyValue, SampleFormat, TypedSamples};

// gdal 3.13 `gdal_translate -of COG -co COMPRESS=LZW` wrote these, 48 by 40 crops in 16 pixel tiles
const GDAL_LZW_BYTE_MASKED: &[u8] = include_bytes!("fixtures/worldcover_byte_lzw_mask.tif");
const GDAL_LZW_INT16_PREDICTOR_2: &[u8] =
    include_bytes!("fixtures/copdem_int16_lzw_predictor2.tif");
const GDAL_LZW_FLOAT32_PREDICTOR_3: &[u8] =
    include_bytes!("fixtures/copdem_float32_lzw_predictor3.tif");

struct GdalLevel<'a> {
    width: usize,
    height: usize,
    masked: usize,
    sum: f64,
    pixels: &'a [(usize, usize, f64)],
}

fn assert_reads_as_gdal_does(cog: &[u8], levels: &[GdalLevel<'_>]) {
    let reader = CogReader::open(cog).unwrap();
    assert_eq!(reader.levels().len(), levels.len());
    for (index, want) in levels.iter().enumerate() {
        let level = &reader.levels()[index];
        assert_eq!((level.width, level.height), (want.width, want.height));
        let values = reader
            .read_window(index, 0, 0, want.width, want.height)
            .unwrap();
        let masked = values.iter().filter(|value| value.is_nan()).count();
        assert_eq!(masked, want.masked, "level {index} masked pixels");
        let sum: f64 = values.iter().filter(|value| !value.is_nan()).sum();
        assert_eq!(sum, want.sum, "level {index} sum in row-major order");
        for &(column, row, value) in want.pixels {
            let got = values[row * want.width + column];
            assert!(
                got == value || (got.is_nan() && value.is_nan()),
                "level {index} pixel {column},{row} is {got}, gdal reads {value}"
            );
        }
    }
}

#[test]
fn test_cog_reader_reads_gdal_lzw_byte_with_a_mask() {
    assert_reads_as_gdal_does(
        GDAL_LZW_BYTE_MASKED,
        &[
            GdalLevel {
                width: 48,
                height: 40,
                masked: 210,
                sum: 94590.0,
                pixels: &[
                    (0, 0, f64::NAN),
                    (17, 5, 60.0),
                    (30, 35, 30.0),
                    (47, 39, 30.0),
                ],
            },
            GdalLevel {
                width: 24,
                height: 20,
                masked: 55,
                sum: 23970.0,
                pixels: &[(0, 0, f64::NAN), (5, 12, 30.0), (23, 19, 30.0)],
            },
            GdalLevel {
                width: 12,
                height: 10,
                masked: 15,
                sum: 6060.0,
                pixels: &[],
            },
        ],
    );
}

#[test]
fn test_cog_reader_reads_gdal_lzw_int16_with_horizontal_predictor() {
    assert_reads_as_gdal_does(
        GDAL_LZW_INT16_PREDICTOR_2,
        &[
            GdalLevel {
                width: 48,
                height: 40,
                masked: 0,
                sum: 3998175.0,
                pixels: &[
                    (0, 0, 2360.0),
                    (17, 5, 2234.0),
                    (30, 35, 1817.0),
                    (47, 39, 1702.0),
                ],
            },
            GdalLevel {
                width: 24,
                height: 20,
                masked: 0,
                sum: 999539.0,
                pixels: &[(0, 0, 2365.0), (5, 12, 2094.0), (23, 19, 1729.0)],
            },
            GdalLevel {
                width: 12,
                height: 10,
                masked: 0,
                sum: 249884.0,
                pixels: &[],
            },
        ],
    );
}

#[test]
fn test_cog_reader_reads_gdal_lzw_float32_with_floating_point_predictor() {
    assert_reads_as_gdal_does(
        GDAL_LZW_FLOAT32_PREDICTOR_3,
        &[
            GdalLevel {
                width: 48,
                height: 40,
                masked: 0,
                sum: 3998142.3671875,
                pixels: &[
                    (0, 0, 2360.1318_f32 as f64),
                    (17, 5, 2233.5674_f32 as f64),
                    (30, 35, 1816.7831_f32 as f64),
                    (47, 39, 1701.5011_f32 as f64),
                ],
            },
            GdalLevel {
                width: 24,
                height: 20,
                masked: 0,
                sum: 999529.2390136719,
                pixels: &[
                    (0, 0, 2364.5476_f32 as f64),
                    (5, 12, 2094.324_f32 as f64),
                    (23, 19, 1729.1656_f32 as f64),
                ],
            },
            GdalLevel {
                width: 12,
                height: 10,
                masked: 0,
                sum: 249878.75170898438,
                pixels: &[],
            },
        ],
    );
}

#[test]
fn test_cog_levels_report_the_sample_layout_gdal_wrote() {
    for (cog, format, predictor) in [
        (GDAL_LZW_INT16_PREDICTOR_2, SampleFormat::I16, 2),
        (GDAL_LZW_FLOAT32_PREDICTOR_3, SampleFormat::F32, 3),
        (GDAL_LZW_BYTE_MASKED, SampleFormat::U8, 1),
    ] {
        let reader = CogReader::open(cog).unwrap();
        for level in reader.levels() {
            assert_eq!(level.sample_format(), format);
            // tiff compression 5 is lzw
            assert_eq!(level.compression(), 5);
            assert_eq!(level.predictor(), predictor);
            assert_eq!(level.nodata(), None);
        }
    }
}

#[test]
fn test_typed_reads_of_gdal_predictor_files_keep_the_file_type_and_its_values() {
    for (cog, format) in [
        (GDAL_LZW_INT16_PREDICTOR_2, SampleFormat::I16),
        (GDAL_LZW_FLOAT32_PREDICTOR_3, SampleFormat::F32),
    ] {
        let reader = CogReader::open(cog).unwrap();
        for (index, level) in reader.levels().iter().enumerate() {
            let typed = reader
                .read_window_typed(index, 0, 0, level.width, level.height)
                .unwrap();
            assert_eq!(typed.len(), 1);
            let read_format = match &typed[0] {
                TypedSamples::I16 { .. } => SampleFormat::I16,
                TypedSamples::F32(_) => SampleFormat::F32,
                other => panic!("level {index} reads as {other:?}"),
            };
            assert_eq!(read_format, format);
            let wide = reader
                .read_window(index, 0, 0, level.width, level.height)
                .unwrap();
            assert_eq!(typed[0].widened(), wide, "level {index}");
        }
    }

    let reader = CogReader::open(GDAL_LZW_INT16_PREDICTOR_2).unwrap();
    let typed = reader.read_window_typed(0, 0, 0, 48, 40).unwrap();
    let TypedSamples::I16 { values, nodata } = &typed[0] else {
        panic!("an int16 file reads as an I16 band");
    };
    assert_eq!(*nodata, None);
    assert_eq!(values[0], 2360);
    assert_eq!(values[5 * 48 + 17], 2234);
}

#[test]
fn test_typed_read_of_a_gdal_byte_file_with_a_mask_and_no_nodata_is_an_error() {
    let reader = CogReader::open(GDAL_LZW_BYTE_MASKED).unwrap();
    let err = reader
        .read_window_typed(0, 0, 0, 48, 40)
        .unwrap_err()
        .to_string();
    assert!(err.contains("mask"), "{err}");
    assert!(err.contains("GDAL_NODATA"), "{err}");
}

#[test]
fn test_cog_levels_read_the_palette_gdal_wrote() {
    // gdal writes each 8 bit colour table component times 257, on overviews too
    let reader = CogReader::open(GDAL_LZW_BYTE_MASKED).unwrap();
    assert_eq!(reader.levels().len(), 3);
    for level in reader.levels() {
        let palette = level.palette().expect("worldcover carries a colour table");
        assert_eq!(palette.len(), 256);
        assert_eq!(palette[0], [0, 0, 0]);
        assert_eq!(palette[10], [0, 100 * 257, 0]);
        assert_eq!(palette[20], [255 * 257, 187 * 257, 34 * 257]);
        assert_eq!(palette[100], [250 * 257, 230 * 257, 160 * 257]);
        assert_eq!(palette[255], [0, 0, 0]);
    }
}

#[test]
fn test_cog_reader_reads_every_geokey_gdal_wrote() {
    let short = |id, value| GeoKey {
        id,
        value: GeoKeyValue::Short(value),
    };
    let doubles = |id, value| GeoKey {
        id,
        value: GeoKeyValue::Doubles(vec![value]),
    };
    let gdal_wgs84 = GeoKeyDirectory {
        keys: vec![
            short(1024, 2),
            // the int16 file says PixelIsPoint, read back as PixelIsArea since the origin moves to the corner
            short(1025, 1),
            short(2048, 4326),
            GeoKey {
                id: 2049,
                value: GeoKeyValue::Ascii("WGS 84".into()),
            },
            short(2054, 9102),
            doubles(2057, 6378137.0),
            doubles(2059, 298.257223563),
        ],
    };
    for cog in [GDAL_LZW_BYTE_MASKED, GDAL_LZW_INT16_PREDICTOR_2] {
        let meta = CogReader::open(cog).unwrap().meta().clone();
        assert_eq!(meta.geo_keys, gdal_wgs84);
        assert_eq!(meta.geo_keys.epsg(), Some(4326));
    }
}
