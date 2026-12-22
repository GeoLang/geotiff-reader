# Changelog

All notable changes to this project will be documented in this file.

## [Unreleased]

## [0.3.1] - 2026-12-21

### Fixed

- 2026-12-17: `CogReader::open` takes a later IFD as an overview only when its NewSubfileType has the reduced-image bit, as GDAL does. A coarse read of a multi-page tiff returned the pixels of another page, and a page of another sample type was listed as a level.
- 2026-12-17: a JPEG or WebP block whose header gives another size than its tile fails before it is decoded. A JPEG header of 65500 by 65500 pixels in a 256 pixel tile allocated 12.9 GB.

## [0.3.0] - 2026-12-17

### Added

- 2026-12-17: Int64, UInt64, CInt16, CInt32, CFloat32 and CFloat64 samples. `SampleFormat` and `TypedSamples` have `I64`, `U64`, `CI16`, `CI32`, `CF32` and `CF64`, with complex samples as `Complex { real, imaginary }`. They read through every codec but LERC, JPEG, WebP and CCITT, in either byte order and interleave, with horizontal differencing on samples of up to 64 bits as libtiff applies it. `tests/samples_past_f64.rs` reads 6 files GDAL 3.13.3 wrote, every sample equal.
- 2026-12-17: `SampleFormat::is_float`, `is_complex` and `fits_f64`, `TypedSamples::format` and `sample_nodata`.

### Changed

- 2026-12-17: a nodata value is a `Nodata`, `F64`, `I64` or `U64`, in `CogLevel::nodata` and `check_nodata`. `GDAL_NODATA` of a 64 bit integer tiff is parsed as that integer, so a value past 2^53 is exact, and `-9999.0` is -9999 as GDAL reads it.
- 2026-12-17: `TypedSamples::widened`, `SampleFormat::encode` and `SampleFormat::decode` return a `Result`, failing for a format whose samples do not fit an f64. `SampleFormat::integer_range` is a range of `i128`.
- 2026-12-17: `from_f64` and `to_f64` are in the trait `F64Sample`, which 64 bit integer and complex samples do not implement.

## [0.2.5] - 2026-12-17

### Added

- 2026-12-17: `CogLevel::south_up` is true for a tiff stored from south to north, whose rows `CogReader` reverses.

## [0.2.4] - 2026-12-13

### Added

- 2026-12-13: `CogReader::rpc_coefficients` returns the GeoTIFF RPCCoefficientTag (50844) as `RpcCoefficients`, in the field order GDAL reads it, whether or not the tiff also has a geotransform. A tag without 92 values is refused there, where GDAL ignores it.

## [0.2.3] - 2026-12-11

### Added

- 2026-12-11: `CogReader::with_overview_file` reads the overviews of a GDAL `.ovr` as levels after the tiff's, and `CogReader::with_mask_file` masks each level with the matching ifd of a GDAL `.msk`, where a 0 sample masks the pixel. Both refuse a tiff with internal overviews or an internal mask, which GDAL reads in their place.

## [0.2.2] - 2026-12-11

### Added

- 2026-12-11: CCITT blocks, TIFF compression 2 (modified Huffman), 3 (Group 3, 1D or 2D) and 4 (Group 4), as `gdal_translate -co NBITS=1 -co COMPRESS=CCITTRLE|CCITTFAX3|CCITTFAX4` writes them, through hayro-ccitt 0.6. FillOrder 2 and uncompressed mode are refused.
- 2026-12-11: LERC blocks, TIFF compression 34887, bare or inside deflate or zstd as LercParameters names, as `COMPRESS=LERC`, `LERC_DEFLATE` and `LERC_ZSTD` write them, lossy too, through lerc-rs 0.8. Pixels a float blob's mask marks invalid read as NaN, as libtiff reads them, and an integer blob with invalid pixels is refused.
- 2026-12-11: `CogReader::with_geotransform` georeferences a reader from a GDAL-order geotransform, such as the GeoTransform of a PAM `.aux.xml`, and sizes every level's pixels from it as GDAL does.

### Changed

- 2026-12-11: rust-version is 1.92, which hayro-ccitt needs.

## [0.2.1] - 2026-12-11

### Added

- 2026-12-11: `CogLevel::masked()` reports whether a level has an internal transparency mask, and `CogReader::read_window_masked` returns a window's samples with the mask's validity per pixel as `MaskedSamples { bands, valid }`, so integer samples under a mask with no nodata keep every value.

## [0.2.0] - 2026-12-10

### Changed

- 2026-12-10: `CogReader::meta()` returns a `Result`. `CogReader::open` opens a file without ModelPixelScale and ModelTiepoint, `georeferencing()` says what it has instead, and `meta()` fails naming it.

### Added

- 2026-12-10: PackBits and LZMA blocks, unsigned samples of 1 to 31 bits read as u8, u16 or u32, 16 bit floats read as f32, striped transparency masks, and south-up files read north-up.

### Fixed

- 2026-12-10: an uncompressed last strip GDAL wrote at full strip height reads. It failed as a block of the wrong length.

## [0.1.1] - 2026-12-10

### Changed

- 2026-12-09: the package is licensed under AGPL-3.0-or-later, was MPL-2.0.

### Fixed

- 2026-12-10: an IFD without SampleFormat reads as unsigned integer and one without BitsPerSample as 1 bit, the TIFF defaults, so GeoJP2 boxes with 8 bit samples and no SampleFormat open. They were read as 64 bit float.

## [0.1.0] - 2026-12-08

### Changed

- 2026-12-08: the package is published as `geolang-geotiff-reader` and its library is still `geotiff_reader`.

### Added

- 2026-11-28: TIFF and GeoTIFF reading moved here from terrano-core: `CogReader`, `GeoTiffDirectories`, `RangeRead`, `read_geotiff_bands` and the GeoKey and sample format types, returning plain `Vec` samples and `TypedSamples`.
- 2026-11-28: `GeoTiffDirectories::open_before_refusal` returns the IFDs read before the first IFD PROJ also stops at, with that `Error::Format` as the refusal, and raises on IFD 0, `Error::Unsupported` and `Error::Io`, as PROJ opens GeoTIFF grids.
- 2026-11-28: `Error::Unsupported` for IFDs PROJ may read and geotiff-reader cannot, such as codecs outside its list and GDAL_METADATA it cannot parse.
- 2026-12-03: big-endian (`MM`) classic TIFF and BigTIFF read through `CogReader`, `GeoTiffDirectories` and `read_geotiff_bands`, with samples swapped before horizontal predictor accumulation as libtiff does. A header that starts with neither `II` nor `MM` now fails with "not a tiff, the header starts with neither II nor MM".

### Changed

- 2026-11-28: reads match GDAL on proj-data grids: horizontal differencing (predictor 2) on float samples, GDAL_METADATA values with entities decoded twice and items without text dropped, GDAL_NODATA narrowed to float on float32 bands, and `read_window_typed` and `TypedSamples::widened` returning stored samples with nodata left as stored.
- 2026-11-28: an IFD whose next IFD offset is cut off by the end of the file reads as the last IFD, as in libtiff, and opens report the first failing IFD in file order.

### Fixed

- 2026-11-28: `File::read_range` raises on a range past the end of the file before allocating it, so a tag counting more bytes than the file holds no longer aborts.
