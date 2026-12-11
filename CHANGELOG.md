# Changelog

All notable changes to this project will be documented in this file.

## [Unreleased]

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
