# PROJ grid fixtures

The `.tif` files in the table are copied unchanged from proj-data 9.8.1 (`/usr/share/proj`, Fedora `proj-data-*` packages). Their licences come from proj-data's `copyright_and_licenses.csv`:

| file | copyright | licence |
| --- | --- | --- |
| `us_noaa_nadcon5_nad83_1997_nad83_2002_prvi.tif` | NOAA, disclaimed | Public domain |
| `us_noaa_nadcon5_nad83_1993_nad83_1997_prvi.tif` | NOAA, disclaimed | Public domain |
| `nz_linz_nzgd2000-ka20161114-grid07.tif` | Land Information New Zealand | CC-BY-4.0 |
| `dk_sdfi_s45b_2022.tif` | Agency for Data Supply and Infrastructure (SDFI) | CC-BY-4.0 |
| `fr_ign_ggker08v2.tif` | Institut Géographique National (IGN) France | Open License France |

`test_vgrid_bigendian.tif`, `test_vgrid_bigendian_bigtiff.tif`, `test_vgrid_pixelispoint.tif` and `test_vgrid_bigtiff.tif` are copied unchanged from PROJ 9.9.0 `data/tests`, © the PROJ contributors, MIT, with PROJ's licence text in `PROJ_COPYING`. The two big-endian files hold the same tags and samples as their little-endian twins `test_vgrid_pixelispoint.tif` and `test_vgrid_bigtiff.tif`.

`ca_nrc_HT2_1997_CGG2013a.gdal_metadata.xml` is the GDAL_METADATA text of proj-data's `ca_nrc_HT2_1997_CGG2013a.tif`, © Natural Resources Canada, OGL-Canada-2.0. The 2 MB grid itself is not copied.

The reference files are tool output, saved with a shell redirect from the files in `/usr/share/proj` with GDAL 3.13.3 and libtiff 4.7.2:

```sh
tiffdump $grid.tif > $grid.tiffdump.txt
gdalinfo -json GTIFF_DIR:$n:$grid.tif > $grid.gdalinfo.$n.json   # one per ifd, n from 1
tiffinfo -d $grid.tif > $grid.tiffinfo.txt
tiffinfo ca_nrc_HT2_1997_CGG2013a.tif | sed -n '/GDAL Metadata: /,/<\/GDALMetadata>/p' \
  | sed '1s/^  GDAL Metadata: //' > ca_nrc_HT2_1997_CGG2013a.gdal_metadata.xml
gdalinfo -json ca_nrc_HT2_1997_CGG2013a.tif > ca_nrc_HT2_1997_CGG2013a.gdalinfo.json
```

`us_noaa_nadcon5_nad83_1993_nad83_1997_prvi.tiffinfo.txt` keeps the first 140 lines of `tiffinfo -d` (`| head -n 140`), the header and the first row of tile (0,0). The full dump of its two 256 pixel tiles is 3 MB.

`dk_sdfi_s45b_2022.tiffinfo.txt` keeps the first 670 lines of `tiffinfo -d` (`| head -n 670`), the header and strips 0 and 1, each 6 rows of 157 pixels of 2 samples.
