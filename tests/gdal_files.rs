use geotiff_reader::{
    CogReader, GeoKey, GeoKeyDirectory, GeoKeyValue, Georeferencing, SampleFormat, TypedSamples,
};

// gdal 3.13 `gdal_translate -of COG -co COMPRESS=LZW` wrote these, 48 by 40 crops in 16 pixel tiles
const GDAL_LZW_BYTE_MASKED: &[u8] = include_bytes!("fixtures/worldcover_byte_lzw_mask.tif");
const GDAL_LZW_INT16_PREDICTOR_2: &[u8] =
    include_bytes!("fixtures/copdem_int16_lzw_predictor2.tif");
const GDAL_LZW_FLOAT32_PREDICTOR_3: &[u8] =
    include_bytes!("fixtures/copdem_float32_lzw_predictor3.tif");

#[derive(Clone, Copy)]
struct GdalLevel<'a> {
    width: usize,
    height: usize,
    masked: usize,
    sum: f64,
    pixels: &'a [(usize, usize, f64)],
}

fn assert_reads_as_gdal_does(cog: &[u8], levels: &[GdalLevel<'_>]) {
    assert_reader_reads_as_gdal_does(&CogReader::open(cog).unwrap(), levels);
}

fn assert_reader_reads_as_gdal_does(reader: &CogReader<&[u8]>, levels: &[GdalLevel<'_>]) {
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
fn test_masked_read_of_a_gdal_byte_file_gives_the_mask_gdal_reads() {
    let reader = CogReader::open(GDAL_LZW_BYTE_MASKED).unwrap();
    let read = reader.read_window_masked(0, 0, 0, 48, 40).unwrap();
    let TypedSamples::U8 { values, nodata } = &read.bands[0] else {
        panic!("a byte file reads as a U8 band");
    };
    assert_eq!(*nodata, None);
    assert_eq!(read.valid.iter().filter(|valid| !**valid).count(), 210);
    assert!(!read.valid[0]);
    assert_eq!((read.valid[5 * 48 + 17], values[5 * 48 + 17]), (true, 60));
    assert_eq!((read.valid[35 * 48 + 30], values[35 * 48 + 30]), (true, 30));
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
        let meta = CogReader::open(cog).unwrap().meta().unwrap().clone();
        assert_eq!(meta.geo_keys, gdal_wgs84);
        assert_eq!(meta.geo_keys.epsg(), Some(4326));
    }
}

// gdal 3.13 wrote these 48 by 40 crops of the same copernicus and worldcover windows, striped unless named
// tiled: `gdal_translate -co NBITS=1, 2, 4 or 12`, `-ot Float16` raw and deflate with each predictor,
// `-co COMPRESS=PACKBITS` and `LZMA`, `-b 1 -mask 2 -co BLOCKYSIZE=16` from a float band with an alpha band,
// `-a_ullr` with the north and south edges swapped, `gdal_edit -a_ulurll`, `gdal_edit -unsetgt` and `-gcp`
const GDAL_NBITS_1: &[u8] = include_bytes!("fixtures/worldcover_tree_cover_nbits1_deflate.tif");
const GDAL_NBITS_2: &[u8] = include_bytes!("fixtures/copdem_nbits2.tif");
const GDAL_NBITS_4_PALETTE: &[u8] = include_bytes!("fixtures/worldcover_palette_nbits4_lzw.tif");
const GDAL_NBITS_12: &[u8] = include_bytes!("fixtures/copdem_nbits12_strips.tif");
const GDAL_FLOAT16: &[u8] = include_bytes!("fixtures/copdem_float16.tif");
const GDAL_FLOAT16_PREDICTOR_2: &[u8] =
    include_bytes!("fixtures/copdem_float16_deflate_predictor2.tif");
const GDAL_FLOAT16_PREDICTOR_3: &[u8] =
    include_bytes!("fixtures/copdem_float16_deflate_predictor3_tiled.tif");
const GDAL_PACKBITS: &[u8] = include_bytes!("fixtures/worldcover_packbits.tif");
const GDAL_LZMA: &[u8] = include_bytes!("fixtures/copdem_float32_lzma.tif");
const GDAL_STRIPED_MASK: &[u8] = include_bytes!("fixtures/copdem_float32_striped_mask.tif");
const GDAL_SOUTH_UP: &[u8] = include_bytes!("fixtures/worldcover_south_up.tif");
const GDAL_ROTATED: &[u8] = include_bytes!("fixtures/worldcover_rotated.tif");
const GDAL_NO_GEOREFERENCING: &[u8] = include_bytes!("fixtures/worldcover_no_georeferencing.tif");
const GDAL_GCPS: &[u8] = include_bytes!("fixtures/worldcover_gcps.tif");
// gdal 3.13 python `Create` with BLOCKYSIZE=16 wrote the first strip only, and filled the other two at
// close, the last one 16 rows long where the image leaves it 8
const GDAL_PADDED_LAST_STRIP: &[u8] = include_bytes!("fixtures/worldcover_padded_last_strip.tif");

// gdal 3.13 wrote these from the crops above: the 1 bit tree cover with `-co NBITS=1 -co BLOCKYSIZE=16` and
// `COMPRESS=CCITTRLE`, `CCITTFAX3` or `CCITTFAX4`, the float32 one with `COMPRESS=LERC` in 16 pixel tiles,
// `LERC_ZSTD` with BLOCKYSIZE=16 and `LERC` with `MAX_Z_ERROR=0.5`, the packbits one with `LERC_DEFLATE`,
// the int16 one with `LERC_ZSTD`, and python `Create` with `COMPRESS=LERC` the float32 one with 119 NaNs
const GDAL_CCITT_RLE: &[u8] = include_bytes!("fixtures/worldcover_tree_cover_ccittrle.tif");
const GDAL_CCITT_FAX3: &[u8] = include_bytes!("fixtures/worldcover_tree_cover_ccittfax3.tif");
const GDAL_CCITT_FAX4: &[u8] = include_bytes!("fixtures/worldcover_tree_cover_ccittfax4.tif");
const GDAL_LERC_TILED: &[u8] = include_bytes!("fixtures/copdem_float32_lerc_tiled.tif");
const GDAL_LERC_ZSTD: &[u8] = include_bytes!("fixtures/copdem_float32_lerc_zstd.tif");
const GDAL_LERC_LOSSY: &[u8] = include_bytes!("fixtures/copdem_float32_lerc_lossy.tif");
const GDAL_LERC_NAN: &[u8] = include_bytes!("fixtures/copdem_float32_lerc_nan.tif");
const GDAL_LERC_DEFLATE_BYTE: &[u8] = include_bytes!("fixtures/worldcover_lerc_deflate.tif");
const GDAL_LERC_ZSTD_INT16: &[u8] = include_bytes!("fixtures/copdem_int16_lerc_zstd.tif");

// gdal 3.13 wrote these from the crops above: the masked byte one with `-co BLOCKYSIZE=7` and
// `--config GDAL_TIFF_INTERNAL_MASK NO`, and the float32 one with `gdaladdo -ro -r average
// --config COMPRESS_OVERVIEW DEFLATE` at 2 and 4
const GDAL_EXTERNAL_MASK_TIFF: &[u8] = include_bytes!("fixtures/worldcover_external_msk.tif");
const GDAL_EXTERNAL_MASK: &[u8] = include_bytes!("fixtures/worldcover_external_msk.tif.msk");
const GDAL_EXTERNAL_OVERVIEWS_TIFF: &[u8] =
    include_bytes!("fixtures/copdem_float32_external_ovr.tif");
const GDAL_EXTERNAL_OVERVIEWS: &[u8] =
    include_bytes!("fixtures/copdem_float32_external_ovr.tif.ovr");

fn assert_base_level_reads_as_gdal_does(tiff: &[u8], format: SampleFormat, want: GdalLevel<'_>) {
    assert_eq!(
        CogReader::open(tiff).unwrap().levels()[0].sample_format(),
        format
    );
    assert_reads_as_gdal_does(tiff, &[want]);
}

#[test]
fn test_cog_reader_unpacks_gdal_nbits_samples_to_the_next_whole_type() {
    let corners = |pixels| GdalLevel {
        width: 48,
        height: 40,
        masked: 0,
        sum: 0.0,
        pixels,
    };
    assert_base_level_reads_as_gdal_does(
        GDAL_NBITS_1,
        SampleFormat::U8,
        GdalLevel {
            sum: 643.0,
            ..corners(&[(0, 0, 1.0), (17, 5, 1.0), (30, 35, 0.0), (47, 39, 0.0)])
        },
    );
    assert_base_level_reads_as_gdal_does(
        GDAL_NBITS_2,
        SampleFormat::U8,
        GdalLevel {
            sum: 1798.0,
            ..corners(&[(0, 0, 0.0), (17, 5, 0.0), (30, 35, 2.0), (47, 39, 3.0)])
        },
    );
    assert_base_level_reads_as_gdal_does(
        GDAL_NBITS_4_PALETTE,
        SampleFormat::U8,
        GdalLevel {
            sum: 10717.0,
            ..corners(&[(0, 0, 6.0), (17, 5, 6.0), (30, 35, 3.0), (47, 39, 3.0)])
        },
    );
    assert_base_level_reads_as_gdal_does(
        GDAL_NBITS_12,
        SampleFormat::U16,
        GdalLevel {
            sum: 2419480.0,
            ..corners(&[
                (0, 0, 1097.0),
                (17, 5, 1056.0),
                (30, 35, 1555.0),
                (47, 39, 1645.0),
            ])
        },
    );
}

#[test]
fn test_a_four_bit_palette_lists_sixteen_colours() {
    let reader = CogReader::open(GDAL_NBITS_4_PALETTE).unwrap();
    let palette = reader.levels()[0].palette().unwrap();
    assert_eq!(palette.len(), 16);
    assert_eq!(palette[10], [0, 100 * 257, 0]);
}

#[test]
fn test_cog_reader_widens_gdal_float16_to_float32_through_each_predictor() {
    for tiff in [
        GDAL_FLOAT16,
        GDAL_FLOAT16_PREDICTOR_2,
        GDAL_FLOAT16_PREDICTOR_3,
    ] {
        assert_base_level_reads_as_gdal_does(
            tiff,
            SampleFormat::F32,
            GdalLevel {
                width: 48,
                height: 40,
                masked: 0,
                sum: 3116586.0,
                pixels: &[
                    (0, 0, 1452.0),
                    (17, 5, 1409.0),
                    (30, 35, 1933.0),
                    (47, 39, 2027.0),
                ],
            },
        );
    }
}

#[test]
fn test_cog_reader_reads_gdal_packbits_and_lzma() {
    assert_base_level_reads_as_gdal_does(
        GDAL_PACKBITS,
        SampleFormat::U8,
        GdalLevel {
            width: 48,
            height: 40,
            masked: 0,
            sum: 107170.0,
            pixels: &[(0, 0, 60.0), (17, 5, 60.0), (30, 35, 30.0), (47, 39, 30.0)],
        },
    );
    assert_base_level_reads_as_gdal_does(
        GDAL_LZMA,
        SampleFormat::F32,
        GdalLevel {
            width: 48,
            height: 40,
            masked: 0,
            sum: 3116586.0842285156,
            pixels: &[
                (0, 0, 1451.9425048828125),
                (17, 5, 1408.643310546875),
                (30, 35, 1933.003173828125),
                (47, 39, 2027.1412353515625),
            ],
        },
    );
}

#[test]
fn test_cog_reader_reads_a_last_strip_gdal_padded_to_full_height() {
    assert_base_level_reads_as_gdal_does(
        GDAL_PADDED_LAST_STRIP,
        SampleFormat::U8,
        GdalLevel {
            width: 48,
            height: 40,
            masked: 0,
            sum: 37520.0,
            pixels: &[(0, 0, 60.0), (17, 5, 60.0), (30, 35, 0.0), (47, 39, 0.0)],
        },
    );
}

#[test]
fn test_cog_reader_applies_a_striped_mask_through_a_short_last_strip() {
    assert_base_level_reads_as_gdal_does(
        GDAL_STRIPED_MASK,
        SampleFormat::F32,
        GdalLevel {
            width: 48,
            height: 40,
            masked: 628,
            sum: 2024275.567993164,
            pixels: &[
                (0, 0, f64::NAN),
                (17, 5, f64::NAN),
                (30, 35, 1680.1650390625),
                (47, 39, 1751.340087890625),
            ],
        },
    );
}

#[test]
fn test_cog_reader_reads_a_south_up_file_north_up() {
    let south_up = CogReader::open(GDAL_SOUTH_UP).unwrap();
    assert!(south_up.levels()[0].south_up());
    let meta = south_up.meta().unwrap();
    // gdalinfo gives the file origin 7.333, 46.656 and pixels 0.000291666 by +0.000275
    assert!((meta.origin_x - 7.333).abs() < 1e-12);
    assert!((meta.origin_y - (46.656 + 40.0 * 0.000275)).abs() < 1e-9);
    assert!((meta.pixel_height - 0.000275).abs() < 1e-12);
    // the same window stored north-up, which gdal reads in file row order as the south-up file
    let stored = CogReader::open(GDAL_PACKBITS)
        .unwrap()
        .read_window(0, 0, 0, 48, 40)
        .unwrap();
    let flipped: Vec<f64> = stored
        .as_chunks::<48>()
        .0
        .iter()
        .rev()
        .flatten()
        .copied()
        .collect();
    assert_eq!(south_up.read_window(0, 0, 0, 48, 40).unwrap(), flipped);
    // a window reaching past the bottom edge reads the rows inside and leaves the rest absent
    let window = south_up.read_window(0, 3, 36, 5, 8).unwrap();
    for row in 0..8 {
        for column in 0..5 {
            let got = window[row * 5 + column];
            match 36 + row < 40 {
                true => assert_eq!(got, flipped[(36 + row) * 48 + 3 + column]),
                false => assert!(got.is_nan(), "row {row} column {column} is {got}"),
            }
        }
    }
}

#[test]
fn test_cog_reader_opens_files_without_a_pixel_grid_and_names_why() {
    for (tiff, reason) in [
        (GDAL_ROTATED, "rotated"),
        (GDAL_NO_GEOREFERENCING, "no georeferencing"),
        (GDAL_GCPS, "3 ground control points"),
    ] {
        let reader = CogReader::open(tiff).unwrap();
        assert_eq!(
            reader.read_window(0, 0, 0, 48, 40).unwrap(),
            CogReader::open(GDAL_PACKBITS)
                .unwrap()
                .read_window(0, 0, 0, 48, 40)
                .unwrap()
        );
        let err = reader.meta().unwrap_err().to_string();
        assert!(err.contains(reason), "{err}");
    }
    let rotated = CogReader::open(GDAL_ROTATED).unwrap();
    let Georeferencing::Rotated(geotransform) = rotated.georeferencing() else {
        panic!("{:?}", rotated.georeferencing());
    };
    // gdal_edit -a_ulurll 7.33 46.67 7.345 46.672 7.329 46.659 on 48 by 40 pixels
    let want = [
        7.33,
        0.015 / 48.0,
        -0.001 / 40.0,
        46.67,
        0.002 / 48.0,
        -0.011 / 40.0,
    ];
    for (got, want) in geotransform.iter().zip(want) {
        assert!((got - want).abs() < 1e-12, "{geotransform:?}");
    }
    let gcps = CogReader::open(GDAL_GCPS).unwrap();
    assert_eq!(gcps.geo_keys().epsg(), Some(4326));
    let Georeferencing::Tiepoints(tiepoints) = gcps.georeferencing() else {
        panic!("{:?}", gcps.georeferencing());
    };
    assert_eq!(tiepoints[1], [48.0, 0.0, 0.0, 7.347, 46.667, 0.0]);
}

#[test]
fn test_cog_reader_names_the_gdal_types_it_does_not_read() {
    let mut int64 = GDAL_LZMA.to_vec();
    let set_short = |tiff: &mut Vec<u8>, tag: u16, value: u16| {
        let count = u16::from_le_bytes([tiff[8], tiff[9]]) as usize;
        let entry = (0..count)
            .map(|index| 10 + index * 12)
            .find(|&at| u16::from_le_bytes([tiff[at], tiff[at + 1]]) == tag)
            .unwrap();
        tiff[entry + 8..entry + 10].copy_from_slice(&value.to_le_bytes());
    };
    set_short(&mut int64, 258, 64);
    set_short(&mut int64, 339, 2);
    let err = CogReader::open(int64.as_slice()).err().unwrap().to_string();
    assert!(err.contains("Int64"), "{err}");
    let mut complex = GDAL_LZMA.to_vec();
    set_short(&mut complex, 258, 64);
    set_short(&mut complex, 339, 6);
    let err = CogReader::open(complex.as_slice())
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("CFloat32"), "{err}");
}

#[test]
fn test_cog_reader_reads_gdal_ccitt_strips() {
    for tiff in [GDAL_CCITT_RLE, GDAL_CCITT_FAX3, GDAL_CCITT_FAX4] {
        assert_base_level_reads_as_gdal_does(
            tiff,
            SampleFormat::U8,
            GdalLevel {
                width: 48,
                height: 40,
                masked: 0,
                sum: 643.0,
                pixels: &[(0, 0, 1.0), (17, 5, 1.0), (30, 35, 0.0), (47, 39, 0.0)],
            },
        );
    }
}

#[test]
fn test_cog_reader_reads_gdal_lerc_bare_and_wrapped() {
    let copdem = GdalLevel {
        width: 48,
        height: 40,
        masked: 0,
        sum: 3116586.0842285156,
        pixels: &[
            (0, 0, 1451.9425048828125),
            (17, 5, 1408.643310546875),
            (30, 35, 1933.003173828125),
            (47, 39, 2027.1412353515625),
        ],
    };
    for tiff in [GDAL_LERC_TILED, GDAL_LERC_ZSTD] {
        assert_base_level_reads_as_gdal_does(tiff, SampleFormat::F32, copdem);
    }
    assert_base_level_reads_as_gdal_does(
        GDAL_LERC_LOSSY,
        SampleFormat::F32,
        GdalLevel {
            sum: 3116580.518432617,
            pixels: &[
                (0, 0, 1451.970458984375),
                (17, 5, 1408.4781494140625),
                (30, 35, 1932.6956787109375),
                (47, 39, 2027.2713623046875),
            ],
            ..copdem
        },
    );
    assert_base_level_reads_as_gdal_does(
        GDAL_LERC_NAN,
        SampleFormat::F32,
        GdalLevel {
            masked: 119,
            sum: 2944241.353515625,
            pixels: &[
                (0, 0, 1451.9425048828125),
                (17, 5, f64::NAN),
                (30, 35, 1933.003173828125),
                (47, 39, 2027.1412353515625),
            ],
            ..copdem
        },
    );
    assert_base_level_reads_as_gdal_does(
        GDAL_LERC_DEFLATE_BYTE,
        SampleFormat::U8,
        GdalLevel {
            sum: 107170.0,
            pixels: &[(0, 0, 60.0), (17, 5, 60.0), (30, 35, 30.0), (47, 39, 30.0)],
            ..copdem
        },
    );
    assert_base_level_reads_as_gdal_does(
        GDAL_LERC_ZSTD_INT16,
        SampleFormat::I16,
        GdalLevel {
            sum: 3998175.0,
            pixels: &[
                (0, 0, 2360.0),
                (17, 5, 2234.0),
                (30, 35, 1817.0),
                (47, 39, 1702.0),
            ],
            ..copdem
        },
    );
}

#[test]
fn test_cog_reader_reads_a_gdal_msk_beside_the_tiff() {
    let reader = CogReader::open(GDAL_EXTERNAL_MASK_TIFF)
        .unwrap()
        .with_mask_file(GDAL_EXTERNAL_MASK)
        .unwrap();
    assert!(reader.levels()[0].masked());
    assert_reader_reads_as_gdal_does(
        &reader,
        &[GdalLevel {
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
        }],
    );
    let internal = CogReader::open(GDAL_LZW_BYTE_MASKED).unwrap();
    let err = internal
        .with_mask_file(GDAL_EXTERNAL_MASK)
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("internal mask"), "{err}");
}

#[test]
fn test_cog_reader_reads_a_gdal_ovr_beside_the_tiff() {
    let reader = CogReader::open(GDAL_EXTERNAL_OVERVIEWS_TIFF)
        .unwrap()
        .with_overview_file(GDAL_EXTERNAL_OVERVIEWS)
        .unwrap();
    let base = GdalLevel {
        width: 48,
        height: 40,
        masked: 0,
        sum: 3116586.0842285156,
        pixels: &[(0, 0, 1451.9425048828125), (47, 39, 2027.1412353515625)],
    };
    assert_reader_reads_as_gdal_does(
        &reader,
        &[
            base,
            GdalLevel {
                width: 24,
                height: 20,
                sum: 779146.5189208984,
                pixels: &[
                    (0, 0, 1446.71630859375),
                    (8, 5, 1498.4525146484375),
                    (23, 19, 2028.770263671875),
                ],
                ..base
            },
            GdalLevel {
                width: 12,
                height: 10,
                sum: 194786.63024902344,
                pixels: &[
                    (0, 0, 1440.1563720703125),
                    (4, 2, 1486.872802734375),
                    (11, 9, 2002.9041748046875),
                ],
                ..base
            },
        ],
    );
    let widths: Vec<f64> = reader
        .levels()
        .iter()
        .map(|level| level.pixel_width)
        .collect();
    assert_eq!(widths[1], widths[0] * 2.0);
    let err = reader
        .with_overview_file(GDAL_EXTERNAL_OVERVIEWS)
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("internal overviews"), "{err}");
}
