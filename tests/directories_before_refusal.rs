use geotiff_reader::{
    CogReader, DirectoriesBeforeRefusal, Error, GeoTiffDirectories, RangeRead, TypedSamples,
};

const GRID_THEN_UNGEOREFERENCED_OVERVIEW: &[u8] =
    include_bytes!("data/grid_then_ungeoreferenced_overview.tif");
const GRID_THEN_UNGEOREFERENCED_OVERVIEW_THEN_GRID: &[u8] =
    include_bytes!("data/grid_then_ungeoreferenced_overview_then_grid.tif");
const GRID_THEN_OLD_DEFLATE_GRID: &[u8] = include_bytes!("data/grid_then_old_deflate_grid.tif");
const GRID_THEN_MALFORMED_GDAL_METADATA: &[u8] =
    include_bytes!("data/grid_then_malformed_gdal_metadata.tif");
const GRID_THEN_NEXT_IFD_PAST_END: &[u8] = include_bytes!("data/grid_then_next_ifd_past_end.tif");
const GRID_WITH_NEXT_IFD_OFFSET_CUT_OFF: &[u8] =
    include_bytes!("data/grid_with_next_ifd_offset_cut_off.tif");
const UNGEOREFERENCED_THEN_GRID: &[u8] = include_bytes!("data/ungeoreferenced_then_grid.tif");
const NZ_GRID: &[u8] = include_bytes!("fixtures/proj_grids/nz_linz_nzgd2000-ka20161114-grid07.tif");

fn opened_before_refusal<R: RangeRead>(source: R) -> DirectoriesBeforeRefusal<R> {
    match GeoTiffDirectories::open_before_refusal(source) {
        Ok(opened) => opened,
        Err(err) => panic!("open_before_refusal raised {err}"),
    }
}

fn open_before_refusal_error(tiff: &[u8]) -> Error {
    match GeoTiffDirectories::open_before_refusal(tiff) {
        Err(err) => err,
        Ok(_) => panic!("open_before_refusal opened a tiff it must raise on"),
    }
}

fn open_error(tiff: &[u8]) -> String {
    match GeoTiffDirectories::open(tiff) {
        Err(err) => err.to_string(),
        Ok(_) => panic!("GeoTiffDirectories::open opened a tiff with a refused ifd"),
    }
}

fn assert_only_the_first_grid<R: RangeRead>(directories: &GeoTiffDirectories<R>, file: &str) {
    let [grid] = directories.directories() else {
        panic!(
            "{file}: {} directories, the first grid only expected",
            directories.directories().len()
        );
    };
    assert_eq!((grid.layout.width, grid.layout.height), (2, 2), "{file}");
    assert_eq!(
        (grid.layout.pixel_width, grid.layout.pixel_height),
        (0.25, 0.25),
        "{file}"
    );
    assert_eq!(
        grid.model_tiepoints,
        vec![[0.0, 0.0, 0.0, 10.0, 50.0, 0.0]],
        "{file}"
    );
    assert_eq!(grid.geo_keys.epsg(), Some(4326), "{file}");
    assert_eq!(
        grid.gdal_metadata_item("grid_name", None),
        Some("first"),
        "{file}"
    );
    let bands = directories.read_window_typed(0, 0, 0, 2, 2).unwrap();
    assert_eq!(
        bands,
        vec![TypedSamples::F32(vec![1.5, -2.25, 3.0, 4.75])],
        "{file}"
    );
}

fn temporary_copy(name: &str, bytes: &[u8]) -> std::fs::File {
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::write(&path, bytes).unwrap();
    std::fs::File::open(path).unwrap()
}

#[test]
fn an_ifd_proj_stops_at_after_a_grid_returns_the_grid_and_the_refusal() {
    for (file, tiff, refusal_text) in [
        (
            "grid_then_ungeoreferenced_overview.tif",
            GRID_THEN_UNGEOREFERENCED_OVERVIEW,
            "ifd has neither a ModelTransformation nor a ModelPixelScale with a ModelTiepoint",
        ),
        (
            "grid_then_ungeoreferenced_overview_then_grid.tif",
            GRID_THEN_UNGEOREFERENCED_OVERVIEW_THEN_GRID,
            "ifd has neither a ModelTransformation nor a ModelPixelScale with a ModelTiepoint",
        ),
        (
            "grid_then_next_ifd_past_end.tif",
            GRID_THEN_NEXT_IFD_PAST_END,
            "range of 2 bytes from 1000000 beyond end of data (396 bytes)",
        ),
    ] {
        let opened = opened_before_refusal(tiff);
        assert_only_the_first_grid(&opened.readable, file);
        let refusal = match opened.refusal {
            Some(refusal @ Error::Format(_)) => refusal.to_string(),
            Some(other) => panic!("{file}: refused with {other:?}, a format error expected"),
            None => panic!("{file}: the second ifd is not refused"),
        };
        assert!(refusal.contains(refusal_text), "{file}: {refusal}");
        assert_eq!(open_error(tiff), refusal, "{file}");
    }
}

#[test]
fn an_ifd_proj_reads_and_geotiff_reader_cannot_raises_after_a_grid() {
    for (file, tiff, error_text) in [
        (
            "grid_then_old_deflate_grid.tif",
            GRID_THEN_OLD_DEFLATE_GRID,
            "compression 32946 not supported",
        ),
        (
            "grid_then_malformed_gdal_metadata.tif",
            GRID_THEN_MALFORMED_GDAL_METADATA,
            "GDAL_METADATA item value has no closing tag",
        ),
    ] {
        let err = open_before_refusal_error(tiff);
        assert!(matches!(err, Error::Unsupported(_)), "{file}: {err:?}");
        let message = err.to_string();
        assert!(message.contains(error_text), "{file}: {message}");
        assert_eq!(open_error(tiff), message, "{file}");
    }
}

#[test]
fn a_refused_first_ifd_raises_even_with_a_grid_after_it() {
    let err = open_before_refusal_error(UNGEOREFERENCED_THEN_GRID).to_string();
    assert!(
        err.contains("ifd has neither a ModelTransformation nor a ModelPixelScale"),
        "{err}"
    );
    assert_eq!(open_error(UNGEOREFERENCED_THEN_GRID), err);
}

#[test]
fn an_ifd_whose_next_ifd_offset_is_cut_off_by_the_end_of_the_file_is_the_last_ifd() {
    let file = "grid_with_next_ifd_offset_cut_off.tif";
    let opened = opened_before_refusal(GRID_WITH_NEXT_IFD_OFFSET_CUT_OFF);
    assert_only_the_first_grid(&opened.readable, file);
    assert!(opened.refusal.is_none(), "{file}");
    let from_file = opened_before_refusal(temporary_copy(file, GRID_WITH_NEXT_IFD_OFFSET_CUT_OFF));
    assert_only_the_first_grid(&from_file.readable, file);
    assert!(from_file.refusal.is_none(), "{file} read from a file");
    let opened = match GeoTiffDirectories::open(GRID_WITH_NEXT_IFD_OFFSET_CUT_OFF) {
        Ok(opened) => opened,
        Err(err) => panic!("{file}: open raised {err}"),
    };
    assert_only_the_first_grid(&opened, file);
    let cog = CogReader::open(GRID_WITH_NEXT_IFD_OFFSET_CUT_OFF).unwrap();
    assert_eq!(cog.levels().len(), 1, "{file}");
}

#[test]
fn a_tiff_with_no_refused_ifd_returns_every_directory_and_no_refusal() {
    let opened = opened_before_refusal(NZ_GRID);
    assert!(opened.refusal.is_none());
    assert_eq!(opened.readable.directories().len(), 2);
}

#[test]
fn a_file_source_raises_on_a_tag_counting_more_bytes_than_the_file_holds() {
    let mut tiff = GRID_THEN_NEXT_IFD_PAST_END.to_vec();
    let entry_count = usize::from(u16::from_le_bytes([tiff[8], tiff[9]]));
    let scale_entry = (0..entry_count)
        .map(|index| 10 + 12 * index)
        .find(|&entry| u16::from_le_bytes([tiff[entry], tiff[entry + 1]]) == 33550)
        .expect("the grid has a ModelPixelScale");
    tiff[scale_entry + 4..scale_entry + 8].copy_from_slice(&u32::MAX.to_le_bytes());
    let source = temporary_copy("model_pixel_scale_of_u32_max_doubles.tif", &tiff);
    let err = match GeoTiffDirectories::open(source) {
        Err(err) => err.to_string(),
        Ok(_) => panic!("a ModelPixelScale of 4294967295 doubles opened"),
    };
    // 4294967295 doubles of 8 bytes
    assert!(err.contains("range of 34359738360 bytes"), "{err}");
    assert!(err.contains("beyond end of data (396 bytes)"), "{err}");
}
