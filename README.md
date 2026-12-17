# geotiff-reader

[![CI](https://github.com/GeoLang/geotiff-reader/actions/workflows/ci.yml/badge.svg)](https://github.com/GeoLang/geotiff-reader/actions)
[![License: AGPL-3.0-or-later](https://img.shields.io/badge/License-AGPL--3.0--or--later-brightgreen.svg)](LICENSE)

TIFF, BigTIFF, GeoTIFF and Cloud Optimized GeoTIFF reader in pure Rust. It fetches only the byte ranges a read needs, so a source backed by HTTP `Range` requests reads a remote file without downloading it. It builds for `wasm32-unknown-unknown` with default features.

```toml
geotiff-reader = { package = "geolang-geotiff-reader", version = "0.3" }
```

## What it reads

- Classic TIFF and BigTIFF, little-endian and big-endian
- Tiles or strips, pixel- or band-interleaved (PlanarConfiguration 1 or 2)
- Uncompressed, LZW, deflate, ZSTD, PackBits, LZMA, JPEG and WebP blocks
- CCITT RLE, Group 3 and Group 4 blocks with supported fill order and coding modes, and LERC blocks with optional deflate or ZSTD wrapping (0.2.2 and later)
- Horizontal (2) predictor on samples of any format, as libtiff applies it, and floating-point (3) predictor
- u8, i8, u16, i16, u32, i32, f32 and f64 samples, unsigned samples of 1 to 31 bits read as the next of u8, u16 and u32, and 16 bit floats read as f32, as GDAL reads NBITS and Float16
- i64 and u64 samples, and complex i16, i32, f32 and f64 ones as `Complex { real, imaginary }`, through the typed reads. An f64 read of them fails naming the format, since they do not fit an f64. CFloat16 fails at open with the type named
- GDAL_NODATA, the TIFF ColorMap and GDAL transparency mask IFDs, tiled or striped
- Overview IFDs, marked by the reduced-image bit of NewSubfileType, with or without their own ModelPixelScale
- GDAL `.ovr` and `.msk` sidecars supplied by the caller (0.2.3 and later)
- Every GeoKey with its GeoDoubleParams and GeoAsciiParams values, ModelPixelScale, ModelTiepoint, ModelTransformation and GDAL_METADATA

GDAL_NODATA on a float32 or float16 band is narrowed to float, as GDAL and PROJ read it. An uncompressed block longer than its rows, as GDAL writes a last strip it filled at close, reads its leading rows. GDAL_METADATA items read as GDAL loads them: values have XML entities decoded twice, attributes once, and an item with no text is left out.

JPEG covers 8 bit greyscale, RGB and YCbCr, and YCbCr reads as RGB the way GDAL returns it. By default it decodes through the pure Rust zune-jpeg, whose YCbCr upsampling and colour conversion differ from GDAL's by a few levels. The `turbojpeg` feature decodes through libjpeg-turbo with fancy upsampling and the accurate integer DCT, as GDAL does. It builds libjpeg-turbo from source, so it needs cmake and a C compiler, plus nasm on x86_64. WebP covers lossy and lossless 3 or 4 band files.

Writing is not supported.

## API

- Use `with_overview_file` to add external levels when the TIFF has no internal overviews, and `with_mask_file` to attach a GDAL mask when the TIFF has no internal mask. When the caller has an external GDAL geotransform, `with_geotransform` can supply it to the reader.
- `read_window_masked` returns typed bands and a separate per-pixel validity mask, including for masked integer bands without a nodata value.
- `CogReader::open(source)` reads every IFD header and treats the first IFD as the image and the later reduced-image IFDs as its overviews. Other pages are skipped. `levels()` lists each level's size, tiles, pixel size and sample layout, `meta()` gives the origin, pixel size and GeoKeys, and `select_level(pixel_width)` picks the coarsest level at least as fine as a target. A file opens without a pixel grid too: `georeferencing()` says whether it has a grid, a rotated ModelTransformation, ground control points only, RPCs only or nothing, `geo_keys()` gives its GeoKeys, and `meta()` is then an `Error::Unsupported` naming which. A ModelTransformation with rows running south reads as a grid, with every read flipped north-up.
- `read_window(level, col0, row0, cols, rows)` returns one band as `Vec<f64>`, `read_window_bands` returns one `Vec<f64>` per band, and both give NaN for nodata, masked pixels and pixels outside the image. `read_window_typed` returns one `TypedSamples` per band in the file's sample type with every sample as stored, nodata included, and `TypedSamples::widened` widens them to `f64` unchanged, or fails for samples that do not fit an `f64`. `CogLevel::nodata` is a `Nodata`, an `i64` or `u64` for 64 bit integers and an `f64` for every other format, which for a complex band is compared with the real part. Tiles with no bytes read as nodata, or zero without one, as GDAL fills them. Masked pixels and pixels outside the image read as nodata, or without one as NaN for floats and zero for integers. A typed read of an integer or complex level with a mask and no nodata is an error.
- `GeoTiffDirectories::open(source)` reads every IFD as a `GeoTiffDirectory` with its own georeferencing, NewSubfileType and GDAL_METADATA items, for files such as PROJ's datum shift grids where later IFDs are subgrids. It fails on the first IFD it cannot read, and on one of 64 bit integer or complex samples, which PROJ reads in no grid. `GeoTiffDirectories::open_before_refusal(source)` reads IFDs the way PROJ reads a grid file: when an IFD after the first fails with `Error::Format`, it returns the IFDs before it as `readable` and the error as `refusal`. `Error::Format` covers the IFDs PROJ also stops at: no georeferencing, an image size, sample layout, PlanarConfiguration, block size or GeoKeyDirectory header PROJ or libtiff refuses, a codec libtiff does not build, and a next IFD offset that loops or points past the end. `Error::Unsupported` covers otherwise readable IFDs with features this reader cannot handle, such as unsupported GDAL_METADATA. It raises at any IFD, as does `Error::Io` and any failure on IFD 0. An IFD whose next IFD offset is cut off by the end of the file is the last IFD, as in libtiff. `read_window_typed(ifd, ...)` reads any IFD.
- `RangeRead` is the byte source. `std::fs::File` and `&[u8]` implement it, and both raise `Error::Format` on a range past the end before allocating it. Override `read_ranges` to fetch the tiles of one window concurrently.
- `read_geotiff_bands(bytes)` reads an uncompressed, pixel-interleaved classic GeoTIFF held in memory, in either byte order.

```rust
use geotiff_reader::CogReader;

let reader = CogReader::open(std::fs::File::open("dem.tif")?)?;
let level = reader.select_level(30.0);
let window = reader.read_window(level, 0, 0, 256, 256)?;
let meta = reader.meta()?;
println!("origin {} {}, epsg {:?}", meta.origin_x, meta.origin_y, meta.geo_keys.epsg());
```

`cargo run --example geotiff_directories -- file.tif` prints each IFD's fields, its GDAL_METADATA items with the name and value as JSON strings, and per band the checksum `gdalinfo -checksum GTIFF_DIR:n:file.tif` prints. Float32 nodata prints with the fewest digits that read back as the same float, as gdalinfo prints it.

## License

AGPL-3.0-or-later, see [LICENSE](LICENSE). The PROJ grid and test fixtures under `tests/fixtures/proj_grids` carry their own licences, listed in the README there.
