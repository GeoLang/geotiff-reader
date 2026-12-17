# usage: python3 write_samples_past_f64_tiffs.py <directory>, with gdal 3.13's python bindings
import sys
from pathlib import Path

import numpy
from osgeo import gdal, osr

gdal.UseExceptions()
out = Path(sys.argv[1])
WIDTH, HEIGHT, BANDS = 40, 24, 2


def scrambled(band):
    index = numpy.arange(WIDTH * HEIGHT, dtype=numpy.uint64).reshape(HEIGHT, WIDTH) + numpy.uint64(band * 10000)
    return index * numpy.uint64(0x9E3779B97F4A7C15)


def values(gdal_type, band):
    bits = scrambled(band)
    high, low = bits >> numpy.uint64(32), bits & numpy.uint64(0xFFFFFFFF)
    match gdal_type:
        case gdal.GDT_UInt64:
            return bits
        case gdal.GDT_Int64:
            return bits.astype(numpy.int64)
        case gdal.GDT_CInt16:
            return high.astype(numpy.int16) + 1j * low.astype(numpy.int16)
        case gdal.GDT_CInt32:
            return high.astype(numpy.int32) + 1j * low.astype(numpy.int32)
        case gdal.GDT_CFloat32:
            return (high.astype(numpy.float32) + 1j * low.astype(numpy.float32)).astype(numpy.complex64)
        case gdal.GDT_CFloat64:
            return high.astype(numpy.float64) / 3 + 1j * (low.astype(numpy.float64) / 7)


def write(name, gdal_type, options, nodata=None, mask=False, overview=False):
    path = str(out / name)
    with gdal.GetDriverByName("GTiff").Create(path, WIDTH, HEIGHT, BANDS, gdal_type, options) as target:
        target.SetGeoTransform((500000, 10, 0, 5000000, 0, -10))
        target.SetSpatialRef(osr.SpatialReference(epsg=32632))
        if nodata is not None:
            target.GetRasterBand(1).SetNoDataValue(nodata)
        for band in range(BANDS):
            cells = values(gdal_type, band)
            if nodata is not None:
                cells[:, 5] = nodata
            target.GetRasterBand(band + 1).WriteArray(cells)
        if mask:
            target.CreateMaskBand(gdal.GMF_PER_DATASET)
            opaque = numpy.full((HEIGHT, WIDTH), 255, numpy.uint8)
            opaque[3] = 0
            target.GetRasterBand(1).GetMaskBand().WriteArray(opaque)
    if overview:
        with gdal.OpenEx(path, gdal.OF_UPDATE) as target:
            target.BuildOverviews("NEAREST", [2])


osr.UseExceptions()
gdal.SetConfigOption("GDAL_TIFF_INTERNAL_MASK", "YES")
tiled = ["TILED=YES", "BLOCKXSIZE=16", "BLOCKYSIZE=16"]
write(
    "int64_bigtiff_tiled_deflate_predictor2_nodata.tif",
    gdal.GDT_Int64,
    [*tiled, "BIGTIFF=YES", "COMPRESS=DEFLATE", "PREDICTOR=2"],
    nodata=-9223372036854775807,
    overview=True,
)
write("uint64_big_endian_band_lzw_predictor2_mask.tif", gdal.GDT_UInt64, ["ENDIANNESS=BIG", "INTERLEAVE=BAND", "COMPRESS=LZW", "PREDICTOR=2"], mask=True)
write("cint16_big_endian_deflate_predictor2.tif", gdal.GDT_CInt16, ["ENDIANNESS=BIG", "COMPRESS=DEFLATE", "PREDICTOR=2"])
write("cint32_big_endian_strips.tif", gdal.GDT_CInt32, ["ENDIANNESS=BIG"])
write("cfloat32_tiled_zstd_nodata.tif", gdal.GDT_CFloat32, [*tiled, "COMPRESS=ZSTD"], nodata=-9999)
write("cfloat64_big_endian_band_deflate.tif", gdal.GDT_CFloat64, ["ENDIANNESS=BIG", "INTERLEAVE=BAND", "COMPRESS=DEFLATE"])
