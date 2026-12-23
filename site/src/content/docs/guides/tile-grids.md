---
title: Tiles in another CRS
description: Vector tiles cut on a national grid instead of Web Mercator, from data that is never reprojected, and how to show them in MapLibre and GDAL.
---

Vector tiles are usually cut on Web Mercator's grid. `--tile-grid` cuts them on a square grid in any of the 9,508 EPSG and ESRI codes of [crs-defs](https://github.com/birkskyum/crs-defs) instead, such as a national grid.

```sh
manby -zg --drop-densest-as-needed \
  --tile-grid=EPSG:2056,2419995.75,1350004.29,1024000 \
  -o buildings.pmtiles buildings-lv95.parquet
```

Data in the grid's own CRS goes into the tiles as it is, without passing through longitude and latitude. Any other CRS that manby reads is reprojected to the grid's.

## The grid

The value is `CRS,LEFT,TOP,SIZE`: tile 0/0/0 is a square of `SIZE` units of the CRS, whose top left corner is at `LEFT`, `TOP`. This is the form of GDAL's `TILING_SCHEME`. Each zoom level splits each tile into four, so its resolution is half of the one before.

| Grid | Value |
| --- | --- |
| Switzerland, LV95 | `EPSG:2056,2419995.75,1350004.29,1024000` |
| New Zealand, NZTM2000Quad | `EPSG:2193,-3260586.7284,10438190.1652,10018754.1714` |
| Longitude and latitude | `EPSG:4326,-180,180,360` |

For a tile matrix set that is published for another tile size, `SIZE` is the width of a tile times the resolution of its first level. The Swiss grid here has the origin and the first resolution of the Swiss standard, eCH-0056, 256 pixels of 4,000 m.

The resolutions have to halve from one zoom to the next, as PMTiles and MapLibre need them to. Many national tile matrix sets have other steps, such as 250, 100, 50, 20 and 10 m, and their tiles can't be made this way.

## What is left out

- **Outside the square.** Features are clipped to tile 0/0/0. The grid does not go around the world, so nothing that leaves it on one side comes back on the other.
- **Beyond the CRS.** A national projection has no position for much of the rest of the world. Points there are left out, and lines and polygons lose those vertices, with a warning. Data of the whole world is best cut to the area first.

`--bbox` stays in longitude and latitude, and `--clip-bounding-box` in the CRS of the input. Both become the rectangle of the grid that holds the box.

`--h3`, `-C`, `-c` and `--detect-longitude-wraparound` work in Web Mercator, and don't go with `--tile-grid`.

## In MapLibre

`manby serve` shows the tileset in its CRS. In a page of your own, MapLibre GL JS 6.15 or later takes the CRS with `addProjection`, and [proj4js](https://github.com/proj4js/proj4js) does the math:

```js
import * as maplibregl from 'maplibre-gl';
import { Protocol } from 'pmtiles';
import proj4 from 'proj4';

maplibregl.addProtocol('pmtiles', new Protocol().tile);
proj4.defs('EPSG:2056', '+proj=somerc +lat_0=46.9524055555556 +lon_0=7.43958333333333 +k_0=1 +x_0=2600000 +y_0=1200000 +ellps=bessel +towgs84=674.374,15.056,405.346 +units=m +no_defs');

maplibregl.addProjection({
  name: 'EPSG:2056',
  projection: proj4('EPSG:4326', 'EPSG:2056'),
  tileMatrixSet: { origin: [2419995.75, 1350004.29], extentAtZoom0: 1024000 },
});

new maplibregl.Map({
  container: 'map',
  center: [7.44, 46.95],
  zoom: 4,
  style: {
    version: 8,
    projection: { type: 'EPSG:2056' },
    sources: { buildings: { type: 'vector', url: 'pmtiles://https://example.com/buildings.pmtiles' } },
    layers: [{ id: 'buildings', type: 'fill', source: 'buildings', 'source-layer': 'buildings' }],
  },
});
```

Every source of that map has to be on the same grid, so a Web Mercator basemap doesn't fit under it. The zooms are the grid's: zoom 4 of the Swiss one is about zoom 9 of Web Mercator.

## In GDAL and other tools

The metadata names the grid with GDAL's keys, `crs`, `tile_origin_upper_left_x`, `tile_origin_upper_left_y` and `tile_dimension_zoom_0`. GDAL reads a directory of tiles made with `-e` in its CRS:

```sh
manby -z10 --tile-grid=EPSG:2056,2419995.75,1350004.29,1024000 -e tiles buildings-lv95.parquet
ogrinfo -al -so tiles/10
```

GDAL's own PMTiles and MBTiles drivers take every archive for Web Mercator, and so do other tools that don't know the keys. `bounds` and `center` are in longitude and latitude, as in every tileset. `manby decode` prints positions as if the tiles were Web Mercator's, with a warning.

`manby join` and `manby merge` keep the grid, and refuse tilesets on different ones.
