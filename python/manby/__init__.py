"""manby builds vector tilesets from geographic features, like tippecanoe,
several times faster.

``tile`` makes a tileset from files, or from tables in memory: a DuckDB
query, a GeoDataFrame, or a Polars or PyArrow table. A table streams to the
manby program in Arrow batches, so a query result need not fit in memory. A
file in a format that GDAL reads and manby does not, such as KML, GPX or
OpenStreetMap, is read with GeoPandas, or with DuckDB's spatial extension.

    import duckdb, manby

    manby.tile("roads.geojson", "roads.pmtiles", "-zg", "--drop-densest-as-needed")
    manby.tile(
        duckdb.sql("SELECT name, geometry FROM 'places.parquet' WHERE country = 'DE'"),
        "places.pmtiles",
        maximum_zoom=14,
        drop_densest_as_needed=True,
    )

The options are tippecanoe's: ``maximum_zoom=14`` is ``--maximum-zoom=14``,
``drop_densest_as_needed=True`` is ``--drop-densest-as-needed``, and a list
repeats an option. Arguments after the output are passed as they are.

``serve`` serves tilesets with a map of them, in the browser or in a notebook,
and ``stats`` reports the sizes of their tiles.
"""

from __future__ import annotations

import atexit
import errno
import json
import os
import re
import shutil
import subprocess
import sys
import sysconfig
import tempfile
import threading
import time
import webbrowser
from typing import Any, Mapping, Sequence

__all__ = ["tile", "serve", "stats", "run", "binary", "Server", "ManbyError"]


def _shown(arg: str) -> str:
    """An argument as an error shows it, with the query of an http(s) URL,
    which may be its credential, as ``?<redacted>``, as manby shows it."""
    return re.sub(r"""(https?://[^\s"'?#]*)\?[^\s"'#]+""", r"\1?<redacted>", arg)


class ManbyError(RuntimeError):
    """manby exited with an error. ``returncode`` is its exit status, as
    tippecanoe's: 100 when the tileset is complete only to a lower zoom."""

    def __init__(self, returncode: int, args: Sequence[str]):
        self.returncode = returncode
        super().__init__(
            "manby exited with status %d: %s"
            % (returncode, " ".join(_shown(a) for a in args))
        )


def binary() -> str:
    """The path of the manby program that this package installed."""
    name = "manby.exe" if os.name == "nt" else "manby"
    dirs = []
    for scheme in (None, "%s_user" % os.name):
        try:
            dirs.append(
                sysconfig.get_path("scripts", scheme)
                if scheme
                else sysconfig.get_path("scripts")
            )
        except KeyError:
            pass
    # pip install --target puts the program beside the package
    here = os.path.dirname(os.path.abspath(__file__))
    dirs.append(os.path.join(os.path.dirname(here), "bin"))
    for d in dirs:
        if d:
            path = os.path.join(d, name)
            if os.path.isfile(path) and os.access(path, os.X_OK):
                return path
    path = shutil.which(name)
    if path:
        return path
    raise FileNotFoundError("the manby program was not found next to its package")


def run(*args: str) -> None:
    """Runs manby with ``args``, as on the command line. For example,
    ``run("join", "-o", "all.pmtiles", "a.pmtiles", "b.pmtiles")``."""
    argv = [binary(), *map(str, args)]
    code = subprocess.call(argv)
    if code != 0:
        raise ManbyError(code, argv[1:])


def _flags(options: Mapping[str, Any]) -> list:
    out = []
    for key, value in options.items():
        flag = "--" + key.replace("_", "-")
        if value is None or value is False:
            continue
        if value is True:
            out.append(flag)
        elif isinstance(value, (list, tuple)):
            out.extend("%s=%s" % (flag, v) for v in value)
        else:
            out.append("%s=%s" % (flag, value))
    return out


_GDAL = re.compile(
    r"\.(kml|kmz|gml|gpx|osm|osm\.pbf|osm\.bz2|gdb|tab|mif|dxf|dgn|sqlite|"
    r"xlsx|xls|ods|topojson|vrt|gmt|jml|nc|e00|shp\.zip|gpkg\.zip)$"
)


def _is_gdal(data: Any) -> bool:
    """Whether ``data`` is a file in a format that GDAL reads and manby does not."""
    if not isinstance(data, (str, os.PathLike)):
        return False
    return _GDAL.search(os.fspath(data).rstrip("/\\").lower()) is not None


def _gdal_stem(path: str) -> str:
    """A file's name without its extension, as manby names its layer."""
    name = os.path.basename(path.rstrip("/\\"))
    return re.sub(r"\.(osm\.[a-z0-9]+|[a-z]+\.zip|[^.]*)$", "", name, flags=re.I) or "layer"


def _quote(x: str) -> str:
    return "'%s'" % x.replace("'", "''")


def _read_gdal(path: str, layer: str | None, out: str, use_geopandas: bool = True) -> Any:
    """The layer ``layer`` of a file that GDAL reads, or its first layer: a
    GeoDataFrame, or with DuckDB the name of a Parquet file written as ``out``."""
    geopandas = None
    if use_geopandas:
        try:
            import geopandas
        except ImportError:
            pass
    if geopandas is not None:
        names = list(geopandas.list_layers(path)["name"])
        return geopandas.read_file(path, layer=layer if layer in names else names[0])
    con = _duckdb("manby reads %s with GeoPandas or DuckDB: pip install geopandas" % os.path.basename(path))
    try:
        file = out + ".parquet"
        con.execute(
            "COPY (SELECT * EXCLUDE (geometry), ST_AsWKB(geometry) AS geometry FROM (%s)) TO %s (FORMAT parquet)"
            % (_gdal_select(con, path, layer), _quote(file))
        )
        return file
    finally:
        con.close()


def _duckdb(why: str, extensions: Sequence[str] = ()) -> Any:
    """A DuckDB connection with the spatial extension, and others named."""
    try:
        import duckdb
    except ImportError:
        raise ImportError(why) from None
    con = duckdb.connect()
    con.execute("INSTALL spatial")
    con.execute("LOAD spatial")
    for e in extensions:
        con.execute("INSTALL %s FROM community" % e)
        con.execute("LOAD %s" % e)
    return con


def _ident(x: str) -> str:
    return '"%s"' % x.replace('"', '""')


def _gdal_select(con: Any, path: str, layer: str | None) -> str:
    """A query of the layer ``layer`` of a file that GDAL reads, or its first
    layer, with its fields and its geometry in WGS 84 as ``geometry``."""
    meta = con.execute(
        "SELECT l.name, l.geometry_fields[1].name, l.geometry_fields[1].crs.auth_name, "
        "l.geometry_fields[1].crs.auth_code, [f.name FOR f IN l.fields] "
        "FROM (SELECT unnest(layers) AS l FROM ST_Read_Meta(?))",
        [path],
    ).fetchall()
    row = next((m for m in meta if m[0] == layer), meta[0] if meta else None)
    # ST_Read names the geometry after the source's column, or geom
    column = _ident(row[1] if row and row[1] else "geom")
    crs = "%s:%s" % (row[2], row[3]) if row and row[2] and row[3] else "EPSG:4326"
    if crs in ("EPSG:4326", "OGC:CRS84"):
        geometry = column
    else:
        geometry = "ST_Transform(%s, %s, 'EPSG:4326', always_xy := true)" % (column, _quote(crs))
    source = _quote(path) + (", layer = " + _quote(row[0]) if row else "")
    # the layer's fields, without the feature ids that DuckDB 2 adds
    fields = "".join(_ident(f) + ", " for f in row[4]) if row else "* EXCLUDE (%s), " % column
    return "SELECT %s%s AS geometry FROM ST_Read(%s)" % (fields, geometry, source)


def _geometry_select(con: Any, relation: str, what: str) -> str:
    """A query of ``relation`` with its geometry, GeoParquet or well-known
    binary in a column named geometry, geom or wkb_geometry, as ``geometry``."""
    columns = con.execute("DESCRIBE SELECT * FROM %s" % relation).fetchall()
    geo = [c[0] for c in columns if str(c[1]).upper().startswith("GEOMETRY")]
    wkb = [
        c[0]
        for c in columns
        if c[0].lower() in ("geometry", "geom", "wkb_geometry") and str(c[1]).upper() == "BLOB"
    ]
    if not geo and not wkb:
        raise ValueError("%s has no geometry column for h3_sql" % what)
    column = _ident((geo or wkb)[0])
    geometry = column if geo else "ST_GeomFromWKB(%s)" % column
    return "SELECT * EXCLUDE (%s), %s AS geometry FROM %s" % (column, geometry, relation)


def _points_select(con: Any, data: Any, layer: str | None, i: int) -> str:
    """A query of a layer's features with their geometry in WGS 84 as
    ``geometry``, for ``h3_sql``."""
    if isinstance(data, (str, bytes, os.PathLike)):
        path = os.fsdecode(data)
        if re.search(r"\.(geo)?parquet$", path, re.I):
            return _geometry_select(con, "read_parquet(%s)" % _quote(path), os.path.basename(path))
        if re.search(r"\.(csv|arrows?|feather|ipc)(\.gz)?$", path, re.I):
            raise ValueError("h3_sql reads Parquet and the files that GDAL reads, not %s" % os.path.basename(path))
        return _gdal_select(con, path, layer)
    table = "__h3_points_%d" % i
    if _is_geodataframe(data):
        g = data
        if g.crs is not None and g.crs.to_epsg() != 4326:
            g = g.to_crs(4326)
        g = g[g.geom_type.isin(["Point", "MultiPoint"])].explode(index_parts=False)
        frame = g.drop(columns=g.geometry.name)
        frame = frame.assign(__lon=g.geometry.x.values, __lat=g.geometry.y.values)
        con.register(table, frame)
        return "SELECT * EXCLUDE (__lon, __lat), ST_Point(__lon, __lat) AS geometry FROM %s" % table
    import pyarrow as pa

    con.register(table, pa.table(data))
    return _geometry_select(con, table, type(data).__name__)


def _write_h3_join(layers: list, h3_sql: Mapping[str, str], file: str) -> str:
    """``h3_sql``: writes the aggregates of the points of each layer in their
    H3 cells of every resolution, by DuckDB, for ``--h3-join``."""
    con = _duckdb("h3_sql is computed by DuckDB: pip install duckdb", ["h3"])
    try:
        aggregates = ", ".join("%s AS %s" % (sql, _ident(name)) for name, sql in h3_sql.items())
        queries = []
        for i, (name, data) in enumerate(layers):
            queries.append(
                "SELECT h3_h3_to_string(h3_latlng_to_cell(ST_Y(__point), ST_X(__point), r::INTEGER)) AS h3, "
                + ("%s AS layer, " % _quote(name) if len(layers) > 1 else "")
                + aggregates
                + " FROM (SELECT * EXCLUDE (geometry), unnest(ST_Dump(geometry)).geom AS __point FROM ("
                + _points_select(con, data, name, i)
                + ") WHERE ST_Dimension(geometry) = 0), range(0, 16) AS __resolutions(r) GROUP BY ALL"
            )
        con.execute("COPY (%s) TO %s (FORMAT parquet)" % (" UNION ALL BY NAME ".join(queries), _quote(file)))
        return file
    finally:
        con.close()


def _is_geodataframe(data: Any) -> bool:
    return any(
        c.__name__ == "GeoDataFrame" and c.__module__.startswith("geopandas")
        for c in type(data).__mro__
    )


def _arrow(data: Any, grid: Any = None) -> Any:
    """``data`` as an object with an Arrow stream, or None if it is a path.
    A GeoDataFrame in the CRS of ``tile_grid`` is left in it."""
    if isinstance(data, (str, bytes, os.PathLike)):
        return None
    if _is_geodataframe(data):
        crs = data.crs
        own = "EPSG:%s" % str(grid or "").split(",")[0].strip().rpartition(":")[2]
        if crs is not None and crs.to_epsg() not in (4326, 3857) and "EPSG:%s" % crs.to_epsg() != own:
            data = data.to_crs(4326)
        return data.to_arrow(geometry_encoding="WKB")
    if hasattr(data, "__arrow_c_stream__"):
        return data
    raise TypeError(
        "manby.tile takes a file name, a GeoDataFrame, or a table with an Arrow "
        "stream, such as a DuckDB relation or a Polars or PyArrow table, not %s"
        % type(data).__name__
    )


def _write_ipc(data: Any, f: Any) -> None:
    """Writes ``data`` to ``f`` as an Arrow IPC stream."""
    try:
        import pyarrow as pa
    except ImportError:
        pa = None
    if pa is not None:
        reader = pa.RecordBatchReader.from_stream(data)
        with pa.ipc.new_stream(f, reader.schema) as w:
            for batch in reader:
                w.write_batch(batch)
        return
    if hasattr(data, "write_ipc_stream"):  # Polars
        data.write_ipc_stream(f)
        return
    raise ImportError("manby needs pyarrow to send this table: pip install pyarrow")


class _Feed(threading.Thread):
    """Writes a table to a named pipe that manby reads, on Unix."""

    def __init__(self, path: str, data: Any, proc: subprocess.Popen):
        super().__init__(daemon=True)
        self.path, self.data, self.proc = path, data, proc
        self.error = None  # type: BaseException | None

    def run(self) -> None:
        try:
            # manby opens the pipes one at a time, in order, and may stop
            # before it opens this one
            while True:
                try:
                    fd = os.open(self.path, os.O_WRONLY | os.O_NONBLOCK)
                    break
                except OSError as e:
                    if e.errno != errno.ENXIO:
                        raise
                    if self.proc.poll() is not None:
                        return
                    time.sleep(0.005)
            os.set_blocking(fd, True)
            with open(fd, "wb") as f:
                _write_ipc(self.data, f)
        except BrokenPipeError:
            pass  # manby stopped; its status says why
        except BaseException as e:
            self.error = e


def tile(
    data: Any,
    output: str | os.PathLike,
    *args: str,
    layer: str | None = None,
    force: bool = True,
    h3_sql: Mapping[str, str] | None = None,
    **options: Any,
) -> str:
    """Makes the tileset ``output`` from ``data``, and gives its path.

    ``data`` is a file name, a GeoDataFrame, a table with an Arrow stream (a
    DuckDB relation, a Polars or PyArrow table), or a dict of layer names to
    any of these. A table's geometry is the column that its GeoArrow or
    GeoParquet metadata names, or a column named ``geometry`` in well-known
    binary. ``layer`` names the layer of a single input. ``force`` overwrites
    an existing tileset. ``h3_sql`` gives the hexagons of ``--h3``
    aggregates in DuckDB SQL, such as ``{"p90": "quantile_cont(price, 0.9)"}``,
    which DuckDB computes over the points of each H3 cell. The other options
    are tippecanoe's long options.
    """
    layers = data if isinstance(data, Mapping) else {layer: data}
    argv = ["-o", os.fspath(output)]
    if force:
        argv.append("--force")
    argv += _flags(options)
    argv += [str(a) for a in args]

    feeds = []
    tmp = None
    read = []
    try:
        for i, (name, d) in enumerate(layers.items()):
            if _is_gdal(d):
                if tmp is None:
                    tmp = tempfile.mkdtemp(prefix="manby-")
                source = os.fspath(d)
                if name is None:
                    # named after the file, as manby names a file's layer
                    name = _gdal_stem(source)
                os.mkdir(os.path.join(tmp, "gdal-%d" % i))
                d = _read_gdal(source, name, os.path.join(tmp, "gdal-%d" % i, _gdal_stem(source)))
            read.append((name, d))
            stream = _arrow(d, options.get("tile_grid"))
            if stream is None:
                if name is None:
                    argv.append(os.fspath(d))
                else:
                    argv.append(
                        "-L" + json.dumps({"file": os.fspath(d), "layer": name})
                    )
                continue
            if tmp is None:
                tmp = tempfile.mkdtemp(prefix="manby-")
            # named as the tileset, which an unnamed layer is named after
            stem = os.path.basename(os.fspath(output)).rsplit(".", 1)[0] or "layer"
            path = os.path.join(tmp, str(i), stem + ".arrows")
            os.mkdir(os.path.dirname(path))
            if hasattr(os, "mkfifo"):
                os.mkfifo(path)
                feeds.append((path, stream))
            else:
                # Windows has no named pipes among its files, so the table is
                # written out first, as the R package writes its tables
                with open(path, "wb") as f:
                    _write_ipc(stream, f)
            source = {"file": path, "format": "arrow"}
            if name is not None:
                source["layer"] = name
            argv.append("-L" + json.dumps(source))

        if h3_sql:
            if len(read) > 1 and any(name is None for name, _ in read):
                raise ValueError("h3_sql with several layers needs each named")
            if tmp is None:
                tmp = tempfile.mkdtemp(prefix="manby-")
            argv.append("--h3-join=" + _write_h3_join(read, h3_sql, os.path.join(tmp, "h3.parquet")))

        proc = subprocess.Popen([binary(), *argv])
        threads = [_Feed(path, stream, proc) for path, stream in feeds]
        for t in threads:
            t.start()
        try:
            code = proc.wait()
        except BaseException:
            proc.kill()
            raise
        for t in threads:
            t.join()
        for t in threads:
            if t.error is not None:
                raise t.error
        if code != 0:
            raise ManbyError(code, argv)
    finally:
        if tmp is not None:
            shutil.rmtree(tmp, ignore_errors=True)
    return os.fspath(output)


class Server:
    """A running ``manby serve``. ``url`` is the map, ``tilejson`` the
    TileJSON of each tileset by name, and ``stop()`` ends it. In a notebook,
    the server shows as its map."""

    def __init__(self, proc: subprocess.Popen, url: str, tilejson: Mapping[str, str]):
        self.process = proc
        self.url = url
        self.tilejson = dict(tilejson)

    def stop(self) -> None:
        """Stops serving."""
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(5)
            except subprocess.TimeoutExpired:
                self.process.kill()

    def __enter__(self) -> "Server":
        return self

    def __exit__(self, *exc: Any) -> None:
        self.stop()

    def __repr__(self) -> str:
        state = "serving" if self.process.poll() is None else "stopped"
        return "<manby.Server %s %s>" % (state, self.url)

    def _repr_html_(self) -> str:
        return '<iframe src="%s" style="width:100%%;height:480px;border:0"></iframe>' % self.url


def serve(
    *tilesets: str | os.PathLike,
    port: int = 8080,
    host: str = "127.0.0.1",
    open: bool | None = None,
) -> Server:
    """Serves PMTiles archives, MBTiles databases or directories of tiles
    until ``stop()``, with a map of them at ``url``. ``open`` opens the map in
    a browser, as it does by default outside a notebook, where the server
    shows as its map instead. ``port=0`` takes any free port. A tileset made
    again while it is served shows when the map is reloaded."""
    argv = [binary(), "serve", "--port", str(port), "--host", host]
    argv += [os.fspath(t) for t in tilesets]
    proc = subprocess.Popen(argv, stdout=subprocess.PIPE, text=True)
    url = proc.stdout.readline().strip()
    if not url:
        raise ManbyError(proc.wait(), argv[1:])
    tilejson = {}
    for _ in tilesets:
        name, _, address = proc.stdout.readline().strip().partition(": ")
        tilejson[name] = address
    server = Server(proc, url, tilejson)
    atexit.register(server.stop)
    if open is None:
        open = "ipykernel" not in sys.modules
    if open:
        webbrowser.open(url)
    return server


def stats(tileset: str | os.PathLike, layers: bool = False, largest: int = 10) -> dict:
    """The sizes of a tileset's tiles at each zoom, as stored, and the
    ``largest`` tiles. ``layers`` also counts the features of each layer at
    each zoom, from every tile. The result is ``manby stats --json``'s."""
    argv = [binary(), "stats", "--json", "--largest=%d" % largest]
    if layers:
        argv.append("--layers")
    argv.append(os.fspath(tileset))
    done = subprocess.run(argv, stdout=subprocess.PIPE, text=True)
    if done.returncode != 0:
        raise ManbyError(done.returncode, argv[1:])
    return json.loads(done.stdout)


def main() -> None:
    """Runs the manby program with this process's arguments."""
    argv = [binary(), *sys.argv[1:]]
    if os.name == "posix":
        os.execv(argv[0], argv)
    sys.exit(subprocess.call(argv))
