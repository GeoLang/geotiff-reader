# Changelog

All notable changes to this project will be documented in this file.

## [Unreleased]

### Added

- 2026-11-28: TIFF and GeoTIFF reading moved here from terrano-core: `CogReader`, `GeoTiffDirectories`, `RangeRead`, `read_geotiff_bands` and the GeoKey and sample format types, returning plain `Vec` samples and `TypedSamples`.

### Changed

- 2026-11-28: reads match GDAL on proj-data grids: horizontal differencing (predictor 2) on float samples, GDAL_METADATA values with entities decoded twice and items without text dropped, GDAL_NODATA narrowed to float on float32 bands, and `read_window_typed` and `TypedSamples::widened` returning stored samples with nodata left as stored.
