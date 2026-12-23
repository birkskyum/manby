---
title: From Python
description: Tiling files, DuckDB queries, GeoDataFrames, and Polars or PyArrow tables from Python, with tippecanoe's tiles.
---

`pip install manby` installs both the `manby` command and the `manby` Python module. `manby.tile` takes a file path, URL, DuckDB query, or data frame, the tileset to write, and tippecanoe's options. The tiles are the ones tippecanoe makes from the same features as FlatGeobuf.

```python
import manby

manby.tile("buildings.parquet", "buildings.pmtiles", "-zg", "--drop-densest-as-needed")
```

Options can be passed as keywords too, named after tippecanoe's long options (with `_` for `-`), with `True` for a flag and a list to repeat one.

```python
manby.tile(
    "buildings.parquet",
    "buildings.pmtiles",
    maximum_zoom="g",
    drop_densest_as_needed=True,
    include=["height", "class"],
)
```

An existing tileset is overwritten unless `force=False`. If manby fails, `manby.ManbyError` has tippecanoe's exit status. For local and remote GeoParquet details (`s3://`, `gs://`, `az://`, `https://`, `--bbox`, CRS handling), see [GeoParquet, Arrow and object storage](../geoparquet/).

## DuckDB

A DuckDB query goes in as it is. Its result streams to manby in Arrow batches, so it need not fit in memory.

```python
import duckdb, manby

con = duckdb.connect()
con.sql("LOAD spatial")
roads = con.sql("""
    SELECT name, class, geometry
    FROM 'roads.parquet'
    WHERE class IN ('motorway', 'trunk', 'primary')
""")
manby.tile(roads, "roads.pmtiles", layer="roads", maximum_zoom=14)
```

The query can also work out the zoom each row shows from, for [`use_attribute_for_minzoom`](../geoparquet/#zooms-from-a-column).

```python
roads = con.sql("""
    SELECT name, class, geometry,
        CASE class WHEN 'motorway' THEN 5 WHEN 'trunk' THEN 7 ELSE 10 END AS shows_from
    FROM 'roads.parquet'
""")
manby.tile(
    roads,
    "roads.pmtiles",
    layer="roads",
    maximum_zoom=14,
    use_attribute_for_minzoom="shows_from",
)
```

## Data frames

A GeoDataFrame in another CRS is reprojected to WGS 84 first, unless it is that of [`tile_grid`](../tile-grids/). A file in a format that manby does not read directly, such as KML, GPX or OpenStreetMap, is read with GeoPandas, or with DuckDB if GeoPandas is not installed. See [Shapefile, GeoPackage and GDAL](../other-formats/#from-r-and-python). `h3_sql` gives the hexagons of `--h3` aggregates written in DuckDB's SQL, as in [Aggregates in SQL](../h3/#aggregates-in-sql).

```python
import geopandas, manby

counties = geopandas.read_file("counties.gpkg")
manby.tile(
    counties,
    "counties.pmtiles",
    layer="counties",
    maximum_zoom="g",
    coalesce_densest_as_needed=True,
)
```

Polars and PyArrow tables go in the same way, as does anything else that exposes an Arrow stream, with the geometry in a GeoArrow column or in a column named `geometry` in well-known binary.

## Layers

A dict names the layers, each a table or a file.

```python
manby.tile({"roads": roads, "places": "places.parquet"}, "map.pmtiles", maximum_zoom=14)
```

## Viewing

`manby.serve` serves tilesets with a map of them, in a browser or in a notebook, and `manby.stats` reports their tiles' sizes and features. [Looking at tilesets](../serve/) has more.

```python
server = manby.serve("roads.pmtiles")
server.stop()
```

## Other commands

`manby.run` runs manby with arguments as on the command line, such as `manby join`.

```python
manby.run("join", "-o", "map.pmtiles", "roads.pmtiles", "places.pmtiles")
```
