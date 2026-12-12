#!/usr/bin/env python3
"""Compare full and incremental MVT builds to a fresh C++ Tippecanoe build."""
import argparse
import gzip
import json
import os
from pathlib import Path
import random
import sqlite3
import subprocess
import tempfile


def feature(rng, key):
    # Include dense and sparse regions and features straddling tile boundaries.
    if key % 3:
        x, y = rng.randrange(-40, 40) / 16, rng.randrange(-40, 40) / 16
    else:
        x, y = rng.randint(-177, 177), rng.randint(-76, 76)
    if key % 11 == 0:
        ring = [[x, y], [x + 2, y], [x + 2, y + 1], [x, y + 1], [x, y]]
        kind, coords = "Polygon", [ring]
    elif key % 7 == 0:
        kind, coords = "LineString", [[x - 1, y], [x, y - 1], [x + 1, y + 1]]
    else:
        kind, coords = "Point", [x, y]
    return {"type": "Feature", "id": key,
            "geometry": {"type": kind, "coordinates": coords},
            "properties": {"label": f"place {key}", "value": rng.randrange(100),
                           "active": key % 2 == 0}}


def run(binary, flags, rows):
    data = "".join(json.dumps(row) + "\n" for row in rows).encode()
    subprocess.run([binary, *flags], input=data, check=True, timeout=90,
                   env={**os.environ, "TIPPECANOE_MAX_THREADS": "4"})


def parquet(path, rows):
    import pyarrow as pa
    import pyarrow.parquet as pq
    from shapely.geometry import shape

    geo = {"version": "1.0.0", "primary_column": "geom",
           "columns": {"geom": {"encoding": "WKB", "geometry_types": []}}}
    schema = pa.schema([("id", pa.int64()), ("label", pa.string()), ("value", pa.int64()),
                        ("active", pa.bool_()), ("geom", pa.binary())],
                       metadata={"geo": json.dumps(geo)})
    features = [{"id": r["id"], **r.get("properties", {}),
                 "geom": shape(r["geometry"]).wkb if r["geometry"] else None} for r in rows]
    pq.write_table(pa.Table.from_pylist(features, schema=schema), path, row_group_size=50)


def tiles(path):
    with sqlite3.connect(f"file:{path}?mode=ro", uri=True) as db:
        return {(z, x, (1 << z) - 1 - y):
                gzip.decompress(raw) if raw[:2] == b"\x1f\x8b" else raw
                for z, x, y, raw in db.execute(
                    "SELECT zoom_level,tile_column,tile_row,tile_data FROM tiles")}


def check(args, directory, seed, recipe):
    rng = random.Random(seed)
    rows = {key: feature(rng, key) for key in range(1, 251)}
    incremental = directory / "updated.mbtiles"
    fresh = directory / "fresh.mbtiles"
    reference = directory / "tippecanoe.mbtiles"
    flags = ["-q", "-l", "test", *recipe.split()]

    def manby(options, rows):
        if args.geoparquet:
            path = directory / "rows.parquet"
            parquet(path, rows)
            if options[0] != "update":
                options.append("--use-attribute-for-id=id")
            run(args.manby, [*options, path], [])
        else:
            # Store commands require a path. A normal build defaults to stdin.
            if options[0] in ("update", "--updatable"):
                options.append("-")
            run(args.manby, options, rows)

    for step in range(4):
        print(f"seed={seed} options={recipe} step={step}", flush=True)
        if step == 0:
            manby(["--updatable", *flags, "-o", incremental], rows.values())
        else:
            changes = []
            for key in rng.sample(list(rows), 3):
                rows[key] = feature(rng, key)
                changes.append(rows[key])
            key = rng.choice(list(rows))
            del rows[key]
            changes.append({"id": key, "type": "Feature", "geometry": None})
            rows[300 + step] = feature(rng, 300 + step)
            changes.append(rows[300 + step])
            manby(["update", "-q", incremental], changes)
        run(args.tippecanoe, [*flags, "-f", "-o", reference], rows.values())
        manby([*flags, "-f", "-o", fresh], rows.values())
        expected = tiles(reference)
        if not expected:
            raise AssertionError("empty reference tileset")
        for path in (fresh, incremental):
            actual = tiles(path)
            different = [k for k in expected.keys() | actual.keys()
                         if actual.get(k) != expected.get(k)]
            if different:
                raise AssertionError(f"{path.name} differs from C++ for {len(different)} tiles, "
                                     f"first coordinates {sorted(different)[:5]}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manby", default="target/release/manby")
    parser.add_argument("--tippecanoe", default="tippecanoe")
    parser.add_argument("--seed", type=int, action="append")
    parser.add_argument("--geoparquet", action="store_true",
                        help="feed Manby equivalent GeoParquet rows (requires pyarrow and shapely)")
    args = parser.parse_args()
    for seed in args.seed or [218, 219]:
        for recipe in ("-z6 -r1", "-z5", "-z5 -O45 --drop-densest-as-needed",
                       "-zg --drop-densest-as-needed"):
            with tempfile.TemporaryDirectory() as work:
                check(args, Path(work), seed, recipe)
