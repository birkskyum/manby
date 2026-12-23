---
title: GeoParquet, Arrow and object storage
description: Tiling local or remote GeoParquet and Arrow files directly, with bounding-box pruning, automatic reprojection, and per-feature zoom columns.
---

manby reads GeoParquet and Arrow IPC files directly, on disk or from object storage and the web, without converting to GeoJSON or FlatGeobuf first. The tiles are the ones tippecanoe makes from the same features as FlatGeobuf.

```sh
manby -zg --drop-densest-as-needed -o buildings.pmtiles buildings.parquet
```

Arrow IPC files and streams, `.arrow`, `.arrows` and `.feather`, read the same way.

For local GeoParquet files with a stable integer ID column, [incremental builds](../updates/#geoparquet) let you send just the changed rows on subsequent builds.

- **Geometry.** The column that the GeoParquet metadata names, or the first with a GeoArrow type, or a column named `geometry` in well-known binary. Rows without a geometry are left out.
- **Coordinates.** Reprojected automatically from the CRS that the GeoParquet or GeoArrow metadata names: longitude and latitude, Web Mercator, or any of the 9,508 EPSG and ESRI codes of [crs-defs](https://github.com/birkskyum/crs-defs), within centimeters of PROJ. Without CRS metadata, `-s` names it. With [`--tile-grid`](../tile-grids/), data that is already in the grid's CRS isn't reprojected at all.
- **Attributes.** Each field of a struct becomes an attribute of its own, such as `names.primary`, and lists and maps become JSON text, as GDAL makes them. Dates and times become ISO 8601 text, with a `Z` for UTC where they have a zone. Binary columns are left out.

## In object storage and on the web

A URL reads GeoParquet in place: one file, a prefix ending in `/`, or a glob, whose files are read in the order of their names as one table. Only the row groups that `--bbox` may overlap are fetched, by byte range, so a city out of a global dataset takes seconds.

```sh
manby -zg --drop-densest-as-needed --bbox=13.08,52.33,13.76,52.68 -o berlin.pmtiles \
  's3://overturemaps-us-west-2/release/2026-10-21.0/theme=places/type=place/*'
```

That reads 29 of the 6,144 row groups of Overture's places, 12 GB in 16 files, in 6 to 25 seconds from Europe. The layer is named after the last part of the path, here `place`.

- **URLs.** `s3://`, `gs://`, `az://` and `https://`. Credentials come from the environment, such as `AWS_ACCESS_KEY_ID` or `GOOGLE_APPLICATION_CREDENTIALS`. Without them, requests go unsigned, as public buckets take them, and an S3 bucket's region is looked up unless `AWS_REGION` gives it.
- **Presigned URLs.** An `https://` URL keeps its query, so a presigned S3 or GCS URL or an Azure SAS URL reads the file it names with no credentials in the environment. The query shows as `?<redacted>` in manby's messages and in the tileset's `generator_options`, and no Referer carries it to a host the server redirects to.
- **`--bbox=minlon,minlat,maxlon,maxlat`** keeps the rows whose geometries' bounding boxes overlap it, from local files as well. Row-group pruning uses GeoParquet 1.1 bounding-box columns or Parquet's native geospatial statistics. The tiles are those of the table of the rows kept.
- **Builds.** The releases, pip, uv, Homebrew and R packages read URLs. Built with cargo, it needs `--features remote`.

## Zooms from a column

In GeoJSON, a feature's [`tippecanoe` object](https://github.com/felt/tippecanoe#geojson-extension) says which zooms it shows at. A table has no such object, so two options take the zooms from columns.

```sh
manby -z14 --use-attribute-for-minzoom=shows_from -o roads.pmtiles roads.parquet
```

- **`--use-attribute-for-minzoom=NAME`** takes the lowest zoom a feature shows at, and **`--use-attribute-for-maxzoom=NAME`** the highest.
- **Values.** Whole numbers from 0 to 32. A row without a value shows at every zoom. Any other value stops the run, and `-T shows_from:int` makes text a number first.
- **Attributes.** The columns become the zooms and are not kept as attributes.
- **Inputs.** Every format takes them, FlatGeobuf, GeoPackage, Shapefile, CSV and GeoJSON properties as well.
- **Tiles.** The ones tippecanoe makes of the same features as GeoJSON, with those zooms in their `tippecanoe` objects.

To stream DuckDB queries or data frames straight into manby without writing a Parquet file first, see [From Python](../python/) and [From R](../r/).
