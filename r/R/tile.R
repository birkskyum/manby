#' Makes a tileset
#'
#' Makes the tileset `output` from `data`, with the tiles that tippecanoe makes
#' from the same features.
#'
#' `data` is a file that manby reads, such as GeoJSON, FlatGeobuf, CSV,
#' GeoParquet, GeoPackage or Shapefile, a file in another format that GDAL
#' reads, or a table:
#'
#' - An sf data frame. One in a CRS other than WGS 84, Web Mercator or that of
#'   `tile_grid` is reprojected to WGS 84 first.
#' - A DuckDB table from dplyr, such as `dplyr::tbl(con, "roads")` or
#'   `dplyr::tbl(con, dplyr::sql("SELECT ..."))`, which DuckDB writes to a
#'   temporary Parquet file, so it need not fit in memory.
#' - An Arrow table or stream, or a data frame, with its geometry in a GeoArrow
#'   column or in a column named `geometry` in well-known binary.
#'
#' A named list makes a layer of each of these. Other tables are written to a
#' temporary Arrow file for manby to read.
#'
#' A file in a format that GDAL reads and manby does not, such as KML, GPX,
#' GML, OpenStreetMap (`.osm.pbf`), SQLite, a File Geodatabase (`.gdb`) or a
#' spreadsheet, is read with sf, or with DuckDB's spatial extension if sf is
#' not installed, and reprojected to WGS 84. The layer's name picks the
#' source's layer of that name, if it has one, and otherwise the first.
#'
#' @param data The features: a file name, a table, or a named list of layers.
#' @param output The tileset to write, such as `"roads.pmtiles"`.
#' @param ... tippecanoe's options. A named argument is a long option, so
#'   `maximum_zoom = 14` is `--maximum-zoom=14`, `drop_densest_as_needed =
#'   TRUE` is `--drop-densest-as-needed`, and a vector repeats an option. Other
#'   arguments are passed as they are, such as `"-zg"`.
#' @param layer The name of the layer, for a single input. Without one, the
#'   layer is named after the file, or for a table after the tileset.
#' @param force Overwrite an existing tileset.
#' @param h3_sql Aggregates for the hexagons of `--h3`, as a named vector of
#'   DuckDB SQL, such as `c(p90 = "quantile_cont(price, 0.9)")`. DuckDB
#'   computes each over the points of each H3 cell, with its spatial and H3
#'   extensions, and the hexagons get them as attributes of those names. The
#'   points of a Parquet file are taken to be in WGS 84.
#' @param quiet Suppress progress and informational output. Set to
#'   `FALSE` to show progress.
#' @return `output`, invisibly.
#' @examples
#' places <- system.file("extdata", "places.geojson", package = "manby")
#' out <- tempfile(fileext = ".pmtiles")
#' tile(places, out, layer = "cities", maximum_zoom = 2)
#' tile_stats(out)$zooms
#'
#' if (requireNamespace("sf", quietly = TRUE)) {
#'   cities <- sf::st_read(places, quiet = TRUE)
#'   tile(list(cities = cities, capitals = cities[1:2, ]), out, maximum_zoom = 2)
#' }
#' unlink(out)
#' @export
tile <- function(data, output, ..., layer = NULL, force = TRUE, h3_sql = NULL, quiet = TRUE) {
  output <- path.expand(as.character(output))
  if (is_layers(data)) {
    if (is.null(names(data)) || !all(nzchar(names(data)))) {
      stop("each layer in the list needs a name", call. = FALSE)
    }
    layers <- data
  } else {
    layers <- list(data)
    names(layers) <- if (is.null(layer)) "" else layer
  }
  dots <- list(...)
  named <- if (is.null(names(dots))) logical(length(dots)) else nzchar(names(dots))
  argv <- c(
    "-o", output,
    if (isTRUE(force)) "--force",
    if (isTRUE(quiet)) "--quiet",
    flags(dots[named]),
    as.character(unlist(dots[!named]))
  )

  tmp <- NULL
  on.exit(if (!is.null(tmp)) unlink(tmp, recursive = TRUE), add = TRUE)
  # named as the tileset, which an unnamed layer is named after
  stem <- sub("\\.[^.]*$", "", basename(output))
  if (!nzchar(stem)) {
    stem <- "layer"
  }
  read <- list()
  for (i in seq_along(layers)) {
    d <- layers[[i]]
    name <- names(layers)[i]
    if (is_path(d) && !is_gdal(d)) {
      file <- path.expand(as.character(d))
    } else {
      if (is.null(tmp)) {
        tmp <- tempfile("manby-")
        dir.create(tmp)
      }
      dir <- file.path(tmp, i)
      dir.create(dir)
      file <- if (is_path(d)) {
        # named after the file, as manby names a file's layer
        path <- path.expand(as.character(d))
        source <- basename(sub("[/\\\\]+$", "", path))
        source <- sub("\\.(osm\\.[a-z0-9]+|[a-z]+\\.zip|[^.]*)$", "", source, ignore.case = TRUE)
        write_gdal(path, name, file.path(dir, if (nzchar(source)) source else stem))
      } else {
        write_table(d, file.path(dir, stem), dots$tile_grid)
      }
    }
    read[[i]] <- list(name = name, data = d, file = file)
    argv <- c(argv, if (nzchar(name)) {
      paste0("-L{\"file\":", json_string(file), ",\"layer\":", json_string(name), "}")
    } else {
      file
    })
  }
  if (length(h3_sql)) {
    if (is.null(tmp)) {
      tmp <- tempfile("manby-")
      dir.create(tmp)
    }
    if (length(read) > 1 && !all(nzchar(names(layers)))) {
      stop("h3_sql with several layers needs each named", call. = FALSE)
    }
    argv <- c(argv, paste0("--h3-join=", write_h3_join(read, h3_sql, file.path(tmp, "h3.parquet"))))
  }
  run(argv)
  invisible(output)
}

#' Runs manby
#'
#' Runs manby with arguments as on the command line, such as `manby join`.
#' Use `"-q"` to suppress progress when building tiles. Use
#' [suppressMessages()] to silence R messages such as the version report.
#'
#' @param ... The arguments.
#' @return Nothing. If manby fails, an error of class `manby_error`, with its
#'   exit status in `status`: 100 when the tileset is complete only to a lower
#'   zoom, as for tippecanoe.
#' @examples
#' places <- system.file("extdata", "places.geojson", package = "manby")
#' out <- tempfile(fileext = ".pmtiles")
#' manby("-q", "-z2", "-o", out, places)
#' tile_stats(out)$zooms
#' unlink(out)
#' @export
manby <- function(...) {
  run(as.character(c(...)))
}

run <- function(args) {
  if (built_in()) {
    result <- builtin_run(args)
    if (result[[1]] != 0) {
      stop(manby_error(result[[1]], args, result[[2]]))
    }
    if (length(result[[2]])) {
      message(result[[2]], appendLF = !endsWith(result[[2]], "\n"))
    }
    return(invisible())
  }
  report <- function(x, proc) message(x, appendLF = FALSE)
  status <- processx::run(
    manby_binary(), args,
    error_on_status = FALSE,
    stdout_callback = report,
    stderr_callback = report
  )$status
  if (status != 0) {
    stop(manby_error(status, args))
  }
  invisible()
}

# Arguments as an error shows them, with the query of an http(s) URL, which
# may be its credential, as ?<redacted>, as manby shows it.
shown <- function(args) {
  gsub("(https?://[^\\s\"'?#]*)\\?[^\\s\"'#]+", "\\1?<redacted>", args, perl = TRUE)
}

manby_error <- function(status, args, detail = character()) {
  structure(
    class = c("manby_error", "error", "condition"),
    list(
      message = paste(
        c(paste0("manby exited with status ", status, ": ", paste(shown(args), collapse = " ")), shown(detail)),
        collapse = "\n"
      ),
      call = NULL,
      status = status
    )
  )
}

flags <- function(options) {
  out <- character()
  for (key in names(options)) {
    flag <- paste0("--", gsub("_", "-", key, fixed = TRUE))
    for (v in as.list(options[[key]])) {
      if (is.null(v) || is.na(v) || isFALSE(v)) {
        next
      }
      out <- c(out, if (isTRUE(v)) {
        flag
      } else if (is.numeric(v)) {
        paste0(flag, "=", format(v, scientific = FALSE, digits = 15, trim = TRUE))
      } else {
        paste0(flag, "=", v)
      })
    }
  }
  out
}

is_layers <- function(x) {
  is.list(x) && !is.object(x)
}

is_path <- function(x) {
  (is.character(x) && length(x) == 1) || inherits(x, "fs_path")
}

#' Whether a file is in a format that GDAL reads and manby does not.
#' @noRd
is_gdal <- function(x) {
  x <- tolower(sub("[/\\\\]+$", "", as.character(x)))
  grepl(paste0(
    "\\.(kml|kmz|gml|gpx|osm|osm\\.pbf|osm\\.bz2|gdb|tab|mif|dxf|dgn|sqlite|",
    "xlsx|xls|ods|topojson|vrt|gmt|jml|nc|e00|shp\\.zip|gpkg\\.zip)$"
  ), x)
}

#' Writes the layer `name` of a file that GDAL reads, or its first layer, for
#' manby to read, as `base` with an extension, and gives the file's name.
#' @noRd
write_gdal <- function(path, name, base, sf = requireNamespace("sf", quietly = TRUE)) {
  if (sf) {
    layers <- sf::st_layers(path)$name
    layer <- if (nzchar(name) && name %in% layers) name else layers[1]
    d <- sf::st_read(path, layer = layer, quiet = TRUE)
    return(write_table(d, base))
  }
  con <- duckdb_connect(paste("manby reads", basename(path), "with sf or DuckDB"))
  on.exit(DBI::dbDisconnect(con, shutdown = TRUE))
  file <- paste0(base, ".parquet")
  DBI::dbExecute(con, paste0(
    "COPY (SELECT * EXCLUDE (geometry), ST_AsWKB(geometry) AS geometry FROM (",
    gdal_select(con, path, name), ")) TO ", DBI::dbQuoteString(con, file), " (FORMAT parquet)"
  ))
  file
}

#' A DuckDB connection with the spatial extension, and others named.
#' @noRd
duckdb_connect <- function(why, extensions = character()) {
  if (!requireNamespace("duckdb", quietly = TRUE)) {
    stop(why, ", and DuckDB is not installed. Install it with install.packages(\"duckdb\").", call. = FALSE)
  }
  con <- DBI::dbConnect(duckdb::duckdb())
  DBI::dbExecute(con, "INSTALL spatial")
  DBI::dbExecute(con, "LOAD spatial")
  for (e in extensions) {
    DBI::dbExecute(con, paste("INSTALL", e, "FROM community"))
    DBI::dbExecute(con, paste("LOAD", e))
  }
  con
}

#' A query of the layer `name` of a file that GDAL reads, or its first layer,
#' with its fields and its geometry in WGS 84 as `geometry`.
#' @noRd
gdal_select <- function(con, path, name) {
  q <- function(x) DBI::dbQuoteString(con, x)
  meta <- DBI::dbGetQuery(con, paste0(
    "SELECT l.name, l.geometry_fields[1].name AS geom, ",
    "l.geometry_fields[1].crs.auth_name AS auth, ",
    "l.geometry_fields[1].crs.auth_code AS code, ",
    "array_to_string([concat('\"', replace(f.name, '\"', '\"\"'), '\"') FOR f IN l.fields], ', ') AS fields ",
    "FROM (SELECT unnest(layers) AS l FROM ST_Read_Meta(", q(path), "))"
  ))
  row <- if (nzchar(name) && name %in% meta$name) match(name, meta$name) else 1
  crs <- if (nrow(meta) && !is.na(meta$auth[row]) && !is.na(meta$code[row])) {
    paste0(meta$auth[row], ":", meta$code[row])
  } else {
    "EPSG:4326"
  }
  # ST_Read names the geometry after the source's column, or geom
  column <- if (nrow(meta) && !is.na(meta$geom[row]) && nzchar(meta$geom[row])) meta$geom[row] else "geom"
  column <- DBI::dbQuoteIdentifier(con, column)
  geometry <- if (crs %in% c("EPSG:4326", "OGC:CRS84")) {
    column
  } else {
    paste0("ST_Transform(", column, ", ", q(crs), ", 'EPSG:4326', always_xy := true)")
  }
  paste0(
    # the layer's fields, without the feature ids that DuckDB 2 adds
    "SELECT ",
    if (!nrow(meta)) {
      paste0("* EXCLUDE (", column, "), ")
    } else if (nzchar(meta$fields[row])) {
      paste0(meta$fields[row], ", ")
    },
    geometry, " AS geometry FROM ST_Read(", q(path),
    if (nrow(meta)) paste0(", layer = ", q(meta$name[row])),
    ")"
  )
}

#' A query of a Parquet file with its geometry, GeoParquet or well-known
#' binary in a column named geometry, geom or wkb_geometry, as `geometry`.
#' @noRd
parquet_select <- function(con, path) {
  from <- paste0("read_parquet(", DBI::dbQuoteString(con, path), ")")
  desc <- DBI::dbGetQuery(con, paste("DESCRIBE SELECT * FROM", from))
  i <- which(startsWith(toupper(desc$column_type), "GEOMETRY"))
  wkb <- length(i) == 0
  if (wkb) {
    i <- which(tolower(desc$column_name) %in% c("geometry", "geom", "wkb_geometry") & desc$column_type == "BLOB")
  }
  if (!length(i)) {
    stop(basename(path), " has no geometry column for h3_sql", call. = FALSE)
  }
  column <- DBI::dbQuoteIdentifier(con, desc$column_name[i[1]])
  paste0(
    "SELECT * EXCLUDE (", column, "), ",
    if (wkb) paste0("ST_GeomFromWKB(", column, ")") else column,
    " AS geometry FROM ", from
  )
}

#' `h3_sql`: writes the aggregates of the points of each layer in their H3
#' cells of every resolution, by DuckDB, for `--h3-join`, and gives the
#' file's name. A layer is its name, the data given and the file manby reads.
#' @noRd
write_h3_join <- function(layers, h3_sql, file) {
  if (is.null(names(h3_sql)) || !all(nzchar(names(h3_sql)))) {
    stop("h3_sql needs a name for each aggregate, such as c(p90 = \"quantile_cont(price, 0.9)\")", call. = FALSE)
  }
  con <- duckdb_connect("h3_sql is computed by DuckDB", "h3")
  on.exit(DBI::dbDisconnect(con, shutdown = TRUE))
  aggregates <- paste0(h3_sql, " AS ", DBI::dbQuoteIdentifier(con, names(h3_sql)), collapse = ", ")
  queries <- vapply(seq_along(layers), function(i) {
    l <- layers[[i]]
    paste0(
      "SELECT h3_h3_to_string(h3_latlng_to_cell(ST_Y(__point), ST_X(__point), r::INTEGER)) AS h3, ",
      if (length(layers) > 1) paste0(DBI::dbQuoteString(con, l$name), " AS layer, "),
      aggregates,
      " FROM (SELECT * EXCLUDE (geometry), unnest(ST_Dump(geometry)).geom AS __point FROM (",
      points_select(con, l$data, l$file, l$name, i),
      ") WHERE ST_Dimension(geometry) = 0), range(0, 16) AS __resolutions(r) GROUP BY ALL"
    )
  }, "")
  DBI::dbExecute(con, paste0(
    "COPY (", paste(queries, collapse = " UNION ALL BY NAME "), ") TO ",
    DBI::dbQuoteString(con, file), " (FORMAT parquet)"
  ))
  file
}

#' A query of a layer's features with their geometry in WGS 84 as `geometry`.
#' @noRd
points_select <- function(con, d, file, name, i) {
  if (!inherits(d, "sf") && !(is.data.frame(d) && any(vapply(d, inherits, NA, "sfc"))) &&
    !inherits(d, "tbl_lazy") && !is_path(d) && requireNamespace("sf", quietly = TRUE)) {
    # a table with its geometry in well-known binary, as sf
    df <- as.data.frame(d)
    wkb <- df$geometry
    df$geometry <- NULL
    d <- sf::st_sf(df, geometry = sf::st_as_sfc(structure(lapply(wkb, as.raw), class = "WKB"), crs = 4326))
  }
  if (inherits(d, "sf") || (is.data.frame(d) && any(vapply(d, inherits, NA, "sfc")))) {
    x <- sf::st_as_sf(d)
    if (!is.na(sf::st_crs(x)) && !isTRUE(sf::st_crs(x)$epsg == 4326)) {
      x <- sf::st_transform(x, 4326)
    }
    x <- x[sf::st_geometry_type(x) %in% c("POINT", "MULTIPOINT"), ]
    x <- suppressWarnings(sf::st_cast(x, "POINT"))
    xy <- sf::st_coordinates(x)
    df <- sf::st_drop_geometry(x)
    for (n in names(df)) {
      df[[n]] <- column(df[[n]], n)
    }
    df <- as.data.frame(Filter(Negate(is.null), df))
    df$`__lon` <- xy[, 1]
    df$`__lat` <- xy[, 2]
    table <- paste0("__h3_points_", i)
    duckdb::duckdb_register(con, table, df)
    return(paste0("SELECT * EXCLUDE (__lon, __lat), ST_Point(__lon, __lat) AS geometry FROM ", table))
  }
  # a file given, or the Parquet file that DuckDB wrote of its table
  source <- if (is_path(d)) path.expand(as.character(d)) else file
  if (grepl("\\.(geo)?parquet$", source, ignore.case = TRUE)) {
    return(parquet_select(con, source))
  }
  if (grepl("\\.(csv|arrows?|feather|ipc)(\\.gz)?$", source, ignore.case = TRUE)) {
    stop("h3_sql reads Parquet and the files that GDAL reads, not ", basename(source), call. = FALSE)
  }
  gdal_select(con, source, name)
}

json_string <- function(x) {
  x <- enc2utf8(as.character(x))
  for (r in list(c("\\", "\\\\"), c("\"", "\\\""), c("\n", "\\n"), c("\r", "\\r"), c("\t", "\\t"))) {
    x <- gsub(r[1], r[2], x, fixed = TRUE)
  }
  paste0("\"", x, "\"")
}

#' Writes a table for manby to read, as `base` with an extension, and gives
#' the file's name. `grid` is the `tile_grid` option.
#' @noRd
write_table <- function(d, base, grid = NULL) {
  if (inherits(d, "tbl_lazy")) {
    con <- dbplyr::remote_con(d)
    if (!inherits(con, "duckdb_connection")) {
      stop(
        "manby::tile reads tables from DuckDB. Collect this one first, ",
        "as an sf data frame for example.",
        call. = FALSE
      )
    }
    file <- paste0(base, ".parquet")
    DBI::dbExecute(con, paste0(
      "COPY (", dbplyr::sql_render(d), ") TO ",
      DBI::dbQuoteString(con, file), " (FORMAT parquet)"
    ))
    return(file)
  }
  file <- paste0(base, ".arrows")
  nanoarrow::write_nanoarrow(arrow_stream(d, grid), file)
  file
}

arrow_stream <- function(d, grid = NULL) {
  if (inherits(d, "sf") || (is.data.frame(d) && any(vapply(d, inherits, NA, "sfc")))) {
    return(sf_stream(d, grid))
  }
  if (is.data.frame(d)) {
    return(frame_stream(d))
  }
  if (inherits(d, "arrow_dplyr_query")) {
    d <- arrow::as_record_batch_reader(d)
  }
  tryCatch(nanoarrow::as_nanoarrow_array_stream(d), error = function(e) {
    stop(
      "manby::tile takes a file name, an sf data frame, a DuckDB table, ",
      "or a table with an Arrow stream, such as an Arrow table, not ",
      class(d)[1],
      call. = FALSE
    )
  })
}

#' An sf data frame as a stream with its geometry in well-known binary, which
#' its GeoParquet metadata names, in WGS 84, Web Mercator or the CRS of `grid`.
#' @noRd
sf_stream <- function(x, grid = NULL) {
  if (!inherits(x, "sf")) {
    x <- sf::st_as_sf(x)
  }
  crs <- sf::st_crs(x)
  own <- if (length(grid)) sub("^.*:", "", trimws(sub(",.*", "", grid[1])))
  if (!is.na(crs) && !isTRUE(as.character(crs$epsg) %in% c("4326", "3857", own))) {
    x <- sf::st_transform(x, 4326)
    crs <- sf::st_crs(4326)
  }
  name <- attr(x, "sf_column")
  geometry <- sf::st_geometry(x)
  df <- sf::st_drop_geometry(x)
  df <- df[!vapply(df, inherits, NA, "sfc")]
  df[[name]] <- unclass(sf::st_as_binary(geometry))
  crs <- if (is.na(crs)) {
    ",\"crs\":null"
  } else if (!isTRUE(crs$epsg == 4326)) {
    paste0(",\"crs\":\"EPSG:", crs$epsg, "\"")
  } else {
    "" # OGC:CRS84
  }
  frame_stream(df, binary = name, geo = paste0(
    "{\"version\":\"1.1.0\",\"primary_column\":", json_string(name),
    ",\"columns\":{", json_string(name),
    ":{\"encoding\":\"WKB\",\"geometry_types\":[]", crs, "}}}"
  ))
}

#' A data frame as a stream, in batches, with the column `binary` as binary
#' even if it is empty, and with GeoParquet metadata `geo`.
#' @noRd
frame_stream <- function(df, binary = NULL, geo = NULL) {
  df <- as.data.frame(df)
  for (name in names(df)) {
    df[[name]] <- column(df[[name]], name)
  }
  types <- lapply(df, nanoarrow::infer_nanoarrow_schema)
  types[binary] <- list(nanoarrow::na_binary())
  schema <- nanoarrow::na_struct(types)
  if (!is.null(geo)) {
    schema <- nanoarrow::nanoarrow_schema_modify(schema, list(metadata = list(geo = geo)))
  }
  n <- nrow(df)
  size <- 65536
  starts <- if (n > 0) seq(1, n, by = size) else integer()
  batches <- lapply(starts, function(s) {
    nanoarrow::as_nanoarrow_array(df[s:min(n, s + size - 1), , drop = FALSE], schema = schema)
  })
  nanoarrow::basic_array_stream(batches, schema = schema)
}

#' A column as nanoarrow writes it: factors as text, quantities as numbers,
#' and other values that Arrow has no type for as text. Lists other than of
#' well-known binary are left out.
#' @noRd
column <- function(x, name) {
  if (inherits(x, "wk_wkb")) {
    return(lapply(unclass(x), identity))
  }
  if (is.factor(x)) {
    return(as.character(x))
  }
  if (inherits(x, "POSIXlt")) {
    x <- as.POSIXct(x)
  }
  if (inherits(x, c("units", "difftime"))) {
    return(as.vector(unclass(x)))
  }
  if (!is.null(tryCatch(nanoarrow::infer_nanoarrow_schema(x), error = function(e) NULL))) {
    return(x)
  }
  if (is.list(x)) {
    warning("manby leaves out the column ", name, ", a list", call. = FALSE)
    return(NULL)
  }
  as.character(x)
}
