use geotiff_reader::{GeoTiffDirectories, GeoTiffDirectory, Nodata, SampleFormat};
use std::error::Error;
use std::fmt::Display;
use std::fs::File;

fn optional<T: Display>(value: Option<T>) -> String {
    value.map_or_else(|| "none".to_owned(), |value| value.to_string())
}

fn joined(values: &[f64]) -> String {
    let texts: Vec<String> = values.iter().map(f64::to_string).collect();
    texts.join(",")
}

fn print_directory(index: usize, directory: &GeoTiffDirectory) {
    let layout = &directory.layout;
    let nodata = layout
        .nodata()
        .map(|nodata| match (layout.sample_format(), nodata) {
            // gdalinfo prints float32 nodata with the fewest digits that read back as the same float
            (SampleFormat::F32, Nodata::F64(value)) => (value as f32).to_string(),
            _ => nodata.to_string(),
        });
    println!(
        "ifd={index} new_subfile_type={} width={} height={} bands={} sample_format={} \
         planar_configuration={} photometric_interpretation={} tiled={} block_width={} \
         block_height={} compression={} predictor={} nodata={}",
        directory.new_subfile_type,
        layout.width,
        layout.height,
        layout.samples,
        layout.sample_format().name(),
        directory.planar_configuration,
        optional(directory.photometric_interpretation),
        layout.tiled(),
        layout.tile_width,
        layout.tile_height,
        layout.compression(),
        layout.predictor(),
        optional(nodata),
    );
    println!(
        "ifd={index} model_pixel_scale={} model_tiepoints={} model_transformation={}",
        optional(directory.model_pixel_scale.map(|scale| joined(&scale))),
        joined(&directory.model_tiepoints.concat()),
        optional(directory.model_transformation.map(|matrix| joined(&matrix))),
    );
    // geotiff GTModelTypeGeoKey is 1024 and GTRasterTypeGeoKey 1025
    println!(
        "ifd={index} model_type={} raster_type={} epsg={}",
        optional(directory.geo_keys.short(1024)),
        optional(directory.geo_keys.short(1025)),
        optional(directory.geo_keys.epsg()),
    );
    for item in &directory.gdal_metadata {
        println!(
            "ifd={index} metadata sample={} role={} name={} value={}",
            optional(item.sample),
            optional(item.role.as_deref()),
            serde_json::Value::from(item.name.as_str()),
            serde_json::Value::from(item.value.as_str()),
        );
    }
}

fn gdal_checksum(values: &[f64], floating: bool) -> i32 {
    // gdal GDALChecksumImage cycles through these primes over the band in row-major order
    const PRIMES: [i32; 11] = [7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43];
    let mut checksum = 0i32;
    for (index, &value) in values.iter().enumerate() {
        let integer = if !floating {
            // gdal reads integer bands as Int32, clamping wider values
            value as i32
        } else if !value.is_finite() {
            i32::MIN
        } else {
            // gdal adds 0.5 and floors, clamping to plus or minus 2147483647
            (value + 0.5).floor().clamp(-2147483647.0, 2147483647.0) as i32
        };
        checksum = (checksum + integer % PRIMES[index % PRIMES.len()]) & 0xffff;
    }
    checksum
}

fn main() -> Result<(), Box<dyn Error>> {
    let path = std::env::args()
        .nth(1)
        .ok_or("usage: geotiff_directories <file.tif>")?;
    let grids = GeoTiffDirectories::open(File::open(&path)?)?;
    for (index, directory) in grids.directories().iter().enumerate() {
        print_directory(index, directory);
        let layout = &directory.layout;
        let (width, height) = (layout.width, layout.height);
        let floating = matches!(
            layout.sample_format(),
            SampleFormat::F32 | SampleFormat::F64
        );
        let bands = grids.read_window_typed(index, 0, 0, width, height)?;
        for (band_index, band) in bands.iter().enumerate() {
            let stored = band.widened()?;
            println!(
                "ifd={index} band={band_index} checksum={} first_value={} centre_value={} \
                 last_value={}",
                gdal_checksum(&stored, floating),
                stored[0],
                stored[height / 2 * width + width / 2],
                stored[stored.len() - 1],
            );
        }
    }
    Ok(())
}
