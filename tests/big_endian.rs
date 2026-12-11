use geotiff_reader::{CogReader, GeoTiffDirectories, TypedSamples, read_geotiff_bands};

// PROJ 9.9.0 data/tests, where test_vgrid_pixelispoint.tif and test_vgrid_bigtiff.tif hold the same tags and samples little-endian
const PROJ_BIG_ENDIAN: &[u8] = include_bytes!("fixtures/proj_grids/test_vgrid_bigendian.tif");
const PROJ_LITTLE_ENDIAN: &[u8] = include_bytes!("fixtures/proj_grids/test_vgrid_pixelispoint.tif");
const PROJ_BIG_ENDIAN_BIGTIFF: &[u8] =
    include_bytes!("fixtures/proj_grids/test_vgrid_bigendian_bigtiff.tif");
const PROJ_LITTLE_ENDIAN_BIGTIFF: &[u8] =
    include_bytes!("fixtures/proj_grids/test_vgrid_bigtiff.tif");

// gdal 3.13 `gdal_translate -co ENDIANNESS=BIG -co TILED=YES -co BLOCKXSIZE=16 -co BLOCKYSIZE=16 -co COMPRESS=LZW -co PREDICTOR=n -co COPY_SRC_OVERVIEWS=YES` wrote the big-endian files from the little-endian COGs
const GDAL_INT16_PREDICTOR_2: &[u8] = include_bytes!("fixtures/copdem_int16_lzw_predictor2.tif");
const GDAL_INT16_PREDICTOR_2_BIG_ENDIAN: &[u8] =
    include_bytes!("fixtures/copdem_int16_lzw_predictor2_big_endian.tif");
const GDAL_FLOAT32_PREDICTOR_3: &[u8] =
    include_bytes!("fixtures/copdem_float32_lzw_predictor3.tif");
const GDAL_FLOAT32_PREDICTOR_3_BIG_ENDIAN: &[u8] =
    include_bytes!("fixtures/copdem_float32_lzw_predictor3_big_endian.tif");

fn assert_directories_match(big_endian: &[u8], little_endian: &[u8], file: &str) {
    let big_directories = GeoTiffDirectories::open(big_endian).unwrap();
    let little_directories = GeoTiffDirectories::open(little_endian).unwrap();
    assert_eq!(
        big_directories.directories().len(),
        little_directories.directories().len(),
        "{file}"
    );
    for (index, (big, little)) in big_directories
        .directories()
        .iter()
        .zip(little_directories.directories())
        .enumerate()
    {
        let size = (little.layout.width, little.layout.height);
        assert_eq!(
            (big.layout.width, big.layout.height),
            size,
            "{file} ifd {index}"
        );
        assert_eq!(
            big.layout.sample_format(),
            little.layout.sample_format(),
            "{file} ifd {index}"
        );
        assert_eq!(
            big.model_pixel_scale, little.model_pixel_scale,
            "{file} ifd {index}"
        );
        assert_eq!(
            big.model_tiepoints, little.model_tiepoints,
            "{file} ifd {index}"
        );
        assert_eq!(big.geo_keys, little.geo_keys, "{file} ifd {index}");
        assert_eq!(
            big.gdal_metadata, little.gdal_metadata,
            "{file} ifd {index}"
        );
        let read = |directories: &GeoTiffDirectories<&[u8]>| {
            directories
                .read_window_typed(index, 0, 0, size.0, size.1)
                .unwrap()
        };
        assert_eq!(
            read(&big_directories),
            read(&little_directories),
            "{file} ifd {index}"
        );
    }
}

fn assert_cog_levels_match(big_endian: &[u8], little_endian: &[u8], file: &str) {
    let big_reader = CogReader::open(big_endian).unwrap();
    let little_reader = CogReader::open(little_endian).unwrap();
    let (big_meta, little_meta) = (big_reader.meta().unwrap(), little_reader.meta().unwrap());
    assert_eq!(
        (big_meta.origin_x, big_meta.origin_y),
        (little_meta.origin_x, little_meta.origin_y),
        "{file}"
    );
    assert_eq!(
        (big_meta.pixel_width, big_meta.pixel_height),
        (little_meta.pixel_width, little_meta.pixel_height),
        "{file}"
    );
    assert_eq!(big_meta.geo_keys, little_meta.geo_keys, "{file}");
    assert_eq!(
        big_reader.levels().len(),
        little_reader.levels().len(),
        "{file}"
    );
    for (index, little) in little_reader.levels().iter().enumerate() {
        let big = &big_reader.levels()[index];
        assert_eq!(
            (big.width, big.height),
            (little.width, little.height),
            "{file} level {index}"
        );
        assert_eq!(
            big.compression(),
            little.compression(),
            "{file} level {index}"
        );
        assert_eq!(big.predictor(), little.predictor(), "{file} level {index}");
        let read = |reader: &CogReader<&[u8]>| {
            reader
                .read_window_typed(index, 0, 0, little.width, little.height)
                .unwrap()
        };
        assert_eq!(
            read(&big_reader),
            read(&little_reader),
            "{file} level {index}"
        );
    }
}

#[test]
fn proj_big_endian_grids_read_as_their_little_endian_twins() {
    for (file, big_endian, little_endian) in [
        (
            "test_vgrid_bigendian.tif",
            PROJ_BIG_ENDIAN,
            PROJ_LITTLE_ENDIAN,
        ),
        (
            "test_vgrid_bigendian_bigtiff.tif",
            PROJ_BIG_ENDIAN_BIGTIFF,
            PROJ_LITTLE_ENDIAN_BIGTIFF,
        ),
    ] {
        assert_directories_match(big_endian, little_endian, file);
        assert_cog_levels_match(big_endian, little_endian, file);

        let directories = GeoTiffDirectories::open(big_endian).unwrap();
        let [grid] = directories.directories() else {
            panic!("{file}: one ifd expected");
        };
        assert_eq!(grid.model_pixel_scale, Some([1.0, 1.0, 0.0]), "{file}");
        assert_eq!(
            grid.model_tiepoints,
            vec![[0.0, 0.0, 0.0, 4.0, 55.0, 0.0]],
            "{file}"
        );
        assert_eq!(grid.geo_keys.epsg(), Some(4326), "{file}");
        assert_eq!(
            directories.read_window_typed(0, 0, 0, 4, 4).unwrap(),
            vec![TypedSamples::F32((1u8..=16).map(f32::from).collect())],
            "{file}"
        );
        // geotiff PixelIsPoint moves the tiepoint at 4, 55 to the corner of its pixel
        let meta = CogReader::open(big_endian).unwrap().meta().unwrap().clone();
        assert_eq!((meta.origin_x, meta.origin_y), (3.5, 55.5), "{file}");
    }
}

#[test]
fn read_geotiff_bands_reads_the_big_endian_proj_grid_as_its_little_endian_twin() {
    let big = read_geotiff_bands(PROJ_BIG_ENDIAN).unwrap();
    let little = read_geotiff_bands(PROJ_LITTLE_ENDIAN).unwrap();
    assert_eq!((big.width, big.height), (4, 4));
    assert_eq!(
        big.bands,
        vec![(1u8..=16).map(f64::from).collect::<Vec<f64>>()]
    );
    assert_eq!(big.bands, little.bands);
    assert_eq!(
        (big.meta.origin_x, big.meta.origin_y),
        (little.meta.origin_x, little.meta.origin_y)
    );
    assert_eq!(
        (big.meta.pixel_width, big.meta.pixel_height),
        (little.meta.pixel_width, little.meta.pixel_height)
    );
    assert_eq!(big.meta.geo_keys, little.meta.geo_keys);
}

#[test]
fn gdal_big_endian_predictor_files_read_as_their_little_endian_sources() {
    for (file, big_endian, little_endian, predictor) in [
        (
            "copdem_int16_lzw_predictor2_big_endian.tif",
            GDAL_INT16_PREDICTOR_2_BIG_ENDIAN,
            GDAL_INT16_PREDICTOR_2,
            2,
        ),
        (
            "copdem_float32_lzw_predictor3_big_endian.tif",
            GDAL_FLOAT32_PREDICTOR_3_BIG_ENDIAN,
            GDAL_FLOAT32_PREDICTOR_3,
            3,
        ),
    ] {
        assert_cog_levels_match(big_endian, little_endian, file);
        let reader = CogReader::open(big_endian).unwrap();
        assert_eq!(reader.levels().len(), 3, "{file}");
        for level in reader.levels() {
            // tiff compression 5 is lzw
            assert_eq!(level.compression(), 5, "{file}");
            assert_eq!(level.predictor(), predictor, "{file}");
        }
    }
}
