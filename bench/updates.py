#!/usr/bin/env python3
"""Time a one-feature edit and verify the resulting PMTiles against a full build."""
import argparse
import hashlib
import json
from pathlib import Path
from statistics import median
import struct
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def build(binary, args, workers):
    command = [binary, *args]
    start = 2 if args[0] == "update" else 1
    command[start:start] = ["-q", "--profile", f"--threads={workers}"]
    p = subprocess.run(command,
                       stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if p.returncode:
        raise RuntimeError(p.stderr.decode(errors="replace")[-2000:])
    return json.loads(p.stderr.splitlines()[-1])["profile"]


def contents(path):
    # The root and leaf directories and the addressed tile bytes. Omit the
    # descriptive metadata, which includes the command and the input path.
    with path.open("rb") as archive:
        header = archive.read(127)
        digest = hashlib.sha256()
        for offset in (8, 40, 56):
            start, size = struct.unpack_from("<QQ", header, offset)
            digest.update(struct.pack("<Q", size))
            archive.seek(start)
            while size:
                data = archive.read(min(size, 1 << 20))
                if not data:
                    raise ValueError("truncated PMTiles")
                size -= len(data)
                digest.update(data)
    return digest.digest()


def benchmark(args, work):
    original = work / "input.geojsonl"
    revised = work / "revised.geojsonl"
    edit = work / "change.geojsonl"
    # Assign the same stable IDs in every build. Keep the original formatting
    # of numeric attributes and coordinates, including those on the edited row.
    with args.input.open("rb") as src, original.open("wb") as before, revised.open("wb") as after:
        for i, line in enumerate(src, 1):
            if not line.startswith(b'{') or (i == 1 and "id" in json.loads(line)):
                raise ValueError("expected a benchmark GeoJSONL file without top-level IDs")
            row = b'{"id":%d,' % i + line[1:]
            before.write(row)
            if i == 1:
                first = row
                row = row.replace(b'"properties":{', b'"properties":{"revised":true,', 1)
                if row == first:
                    raise ValueError("expected nonempty properties")
                changed = row
            after.write(row)
    flags = ["-l", "features", f"-z{args.zoom}"]
    versions = [args.binary] + ([args.baseline] if args.baseline else [])
    archives = [work / f"world{i}.pmtiles" for i in range(len(versions))]
    for binary, output in zip(versions, archives):
        build(binary, ["--updatable", *flags, "-o", output, original], args.threads)
    times = [[] for _ in versions]
    full_times = []
    fresh = work / "fresh.pmtiles"
    for i in range(args.runs + 1):
        edit.write_bytes(changed if i % 2 == 0 else first)
        jobs = list(range(len(versions) + 1))
        for j in jobs if i % 2 == 0 else reversed(jobs):
            if j == len(versions):
                p = build(args.binary, ["-f", *flags, "-o", fresh,
                                        revised if i % 2 == 0 else original], args.threads)
                target, label = full_times, "full"
            else:
                p = build(versions[j], ["update", archives[j], edit], args.threads)
                target, label = times[j], str(versions[j])
            if i:
                target.append(p["seconds"])
            print(i, label, {key: p[key] for key in ("seconds", "peak_rss_bytes", "tiles",
                  "tile_passes_rebuilt", "tile_passes_reused", "branches_reused") if key in p}, flush=True)
        expected = contents(fresh)
        for path in archives:
            if contents(path) != expected:
                raise AssertionError(f"{path} differs from fresh build on iteration {i}")
    for binary, values in zip([*versions, "full"], times + [full_times]):
        print(binary, "median seconds", round(median(values), 3))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("input", type=Path, nargs="?",
                        default=ROOT / "bench/data/tl_2024_us_primaryroads.geojsonl")
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/manby")
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--zoom", type=int, default=14)
    parser.add_argument("--threads", type=int, default=8)
    parser.add_argument("--runs", type=int, default=3)
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be positive")
    with tempfile.TemporaryDirectory() as tmp:
        benchmark(args, Path(tmp))
