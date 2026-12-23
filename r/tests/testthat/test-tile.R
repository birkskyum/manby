# The same features from sf, a data frame, nanoarrow, Arrow and DuckDB make
# the tiles that manby makes from GDAL's FlatGeobuf of them, as tippecanoe.
# In webR and from CRAN, manby is built into the package; in webR the
# programs are left out. At most two threads, as CRAN asks.

webr <- manby:::in_webr()
built_in <- manby:::built_in()
skip_if(!built_in && inherits(try(manby_binary(), silent = TRUE), "try-error"), "manby is not available")
skip_if_not_installed("sf")

# A PMTiles archive's tile data and layers.
tiles <- function(path) {
  con <- file(path, "rb")
  on.exit(close(con))
  h <- readBin(con, "integer", n = 32, size = 4)
  at <- function(i) h[i + 1] + h[i + 2] * 2^32
  seek(con, at(6))
  metadata <- readBin(con, "raw", n = at(8))
  seek(con, at(14))
  data <- readBin(con, "raw", n = at(16))
  json <- rawToChar(memDecompress(metadata, type = "gzip"))
  list(data = data, layers = jsonlite::fromJSON(json)$vector_layers$id)
}

n <- 20000
i <- seq_len(n) - 1
points <- sf::st_as_sf(
  data.frame(
    n = as.integer(i),
    kind = paste0("k", i %% 13),
    score = i / 7,
    x = -10 + 40 * ((i * 7919) %% n) / n,
    y = 35 + 25 * ((i * 104729) %% n) / n
  ),
  coords = c("x", "y"),
  crs = 4326
)
wkb <- sf::st_drop_geometry(points)
wkb$geometry <- unclass(sf::st_as_binary(sf::st_geometry(points)))

dir <- withr::local_tempdir()
fgb <- file.path(dir, "points.fgb")
sf::st_write(points, fgb, layer_options = "SPATIAL_INDEX=NO", quiet = TRUE)

make <- function(data, name, ...) {
  out <- file.path(dir, name, "points.pmtiles")
  dir.create(dirname(out))
  expect_equal(tile(data, out, maximum_zoom = "g", drop_densest_as_needed = TRUE, quiet = TRUE, threads = 2, ...), out)
  tiles(out)
}

# named as the tables' layers are, after the tileset
reference <- make(fgb, "fgb", layer = "points")

test_that("an sf data frame makes tippecanoe's tiles", {
  t <- make(points, "sf")
  expect_equal(t$layers, "points")
  expect_identical(t$data, reference$data)
})

test_that("an sf data frame in the CRS of tile_grid is left as it is", {
  xy <- sf::st_coordinates(points)
  near <- points[xy[, 1] > 6 & xy[, 1] < 10 & xy[, 2] > 46 & xy[, 2] < 47.5, ]
  lv95 <- sf::st_transform(near, 2056)
  file <- file.path(dir, "lv95.fgb")
  sf::st_write(lv95, file, layer_options = "SPATIAL_INDEX=NO", quiet = TRUE)
  made <- lapply(list(sf = lv95, fgb = file), function(data) {
    out <- tempfile(tmpdir = dir, fileext = ".pmtiles")
    tile(data, out, layer = "points", maximum_zoom = 14, tile_grid = "EPSG:2056,2419995.75,1350004.29,1024000")
    tiles(out)$data
  })
  expect_identical(made$sf, made$fgb)
})

test_that("a data frame with well-known binary makes the same tiles", {
  expect_identical(make(wkb, "wkb")$data, reference$data)
  expect_identical(make(nanoarrow::as_nanoarrow_array_stream(wkb), "nanoarrow")$data, reference$data)
})

test_that("an Arrow table makes the same tiles", {
  skip_if_not_installed("arrow")
  expect_identical(make(arrow::as_arrow_table(wkb), "arrow")$data, reference$data)
})

test_that("a DuckDB table makes the same tiles", {
  skip_if_not_installed("duckdb")
  skip_if_not_installed("dbplyr")
  con <- DBI::dbConnect(duckdb::duckdb())
  on.exit(DBI::dbDisconnect(con, shutdown = TRUE))
  duckdb::duckdb_register(con, "points", wkb)
  expect_identical(make(dplyr::tbl(con, "points"), "duckdb")$data, reference$data)
  query <- dplyr::tbl(con, dplyr::sql("SELECT * FROM points WHERE kind = 'k3'"))
  expect_true(length(make(query, "query")$data) > 0)
})

test_that("an sf data frame in another CRS is reprojected", {
  t <- make(sf::st_transform(points, 3035), "projected")
  expect_equal(t$layers, "points")
  expect_true(length(t$data) > 0)
})

test_that("a file that GDAL reads makes the same tiles, through sf and DuckDB", {
  # GDAL's SQLite driver fails in webR's sf
  skip_if(webr, "webR")
  sqlite <- file.path(dir, "points.sqlite")
  sf::st_write(points, sqlite, quiet = TRUE)
  expect_true(is_gdal(sqlite))
  expect_false(is_gdal(fgb))
  t <- make(sqlite, "sqlite")
  expect_equal(t$layers, "points")
  expect_identical(t$data, reference$data)

  skip_if_not_installed("duckdb")
  skip_on_cran()
  projected <- file.path(dir, "projected.sqlite")
  sf::st_write(sf::st_transform(points, 3035), projected, quiet = TRUE)
  out <- file.path(dir, "duckdb-gdal")
  dir.create(out)
  file <- write_gdal(sqlite, "", file.path(out, "points"), sf = FALSE)
  expect_identical(make(file, "duckdb-sqlite", layer = "points")$data, reference$data)
  # reprojected there and back, so near but not the same
  file <- write_gdal(projected, "", file.path(out, "projected"), sf = FALSE)
  expect_true(length(make(file, "duckdb-projected", layer = "points")$data) > 0)
})

test_that("h3_sql gives the hexagons DuckDB's aggregates", {
  skip_if(webr, "webR")
  skip_if_not_installed("duckdb")
  skip_on_cran()
  # DuckDB 2.0.1 has no h3 extension published
  skip_if(packageVersion("duckdb") == "2.0.1", "DuckDB 2.0.1 has no h3 extension")
  fields <- function(path) {
    con <- file(path, "rb")
    on.exit(close(con))
    h <- readBin(con, "integer", n = 32, size = 4)
    seek(con, h[7] + h[8] * 2^32)
    json <- rawToChar(memDecompress(readBin(con, "raw", n = h[9] + h[10] * 2^32), type = "gzip"))
    layers <- jsonlite::fromJSON(json, simplifyDataFrame = FALSE)$vector_layers
    names(layers[[which(endsWith(vapply(layers, `[[`, "", "id"), "_h3"))]]$fields)
  }
  sql <- c(mean_score = "avg(score)", kinds = "count(DISTINCT kind)")
  out <- file.path(dir, "h3sql.pmtiles")
  tile(points, out, maximum_zoom = 6, h3_no_points = TRUE, h3_sql = sql, quiet = TRUE, threads = 2)
  expect_true(all(c("mean_score", "kinds", "point_count") %in% fields(out)))

  sqlite <- file.path(dir, "h3sql.sqlite")
  sf::st_write(points, sqlite, quiet = TRUE)
  out <- file.path(dir, "h3sql-gdal.pmtiles")
  tile(sqlite, out, layer = "points", maximum_zoom = 6, h3_no_points = TRUE, h3_sql = sql, quiet = TRUE, threads = 2)
  expect_true(all(c("mean_score", "kinds") %in% fields(out)))
  expect_error(tile(points, out, h3 = TRUE, h3_sql = "avg(score)"), "needs a name")
})

test_that("a list makes layers", {
  out <- file.path(dir, "layers.pmtiles")
  tile(list(a = points, b = fgb), out, maximum_zoom = 4, quiet = TRUE, threads = 2)
  expect_equal(tiles(out)$layers, c("a", "b"))
  expect_error(tile(list(points), out), "needs a name")
})

test_that("an error from manby is a manby_error", {
  e <- tryCatch(
    tile(points, file.path(dir, "bad.pmtiles"), maximum_zoom = "x", quiet = TRUE),
    manby_error = function(e) e
  )
  expect_s3_class(e, "manby_error")
  expect_true(e$status != 0)
})

test_that("an error shows no URL's query", {
  url <- "https://h/a.parquet?X-Amz-Signature=SECRET"
  e <- manby_error(1, c("-o", "x.pmtiles", url), paste("Could not read", url))
  expect_match(e$message, "https://h/a.parquet?<redacted>", fixed = TRUE)
  expect_no_match(e$message, "SECRET", fixed = TRUE)
})

test_that("options become tippecanoe's long options", {
  expect_equal(
    flags(list(maximum_zoom = 14, drop_densest_as_needed = TRUE, quiet = FALSE, include = c("a", "b"), x = NULL, r = 2.5, n = 1e6)),
    c("--maximum-zoom=14", "--drop-densest-as-needed", "--include=a", "--include=b", "--r=2.5", "--n=1000000")
  )
})

test_that("serve serves a tileset and its map", {
  skip_if(webr, "webR can't run programs")
  server <- serve(file.path(dir, "fgb", "points.pmtiles"), port = 0, open = FALSE)
  on.exit(server$stop())
  expect_s3_class(server, "manby_server")
  expect_equal(names(server$tilejson), "points")
  expect_equal(jsonlite::fromJSON(server$tilejson[["points"]])$vector_layers$id, "points")
  expect_true(any(grepl("maplibre-gl", readLines(server$url, warn = FALSE))))
  server$stop()
  expect_false(server$alive())
  expect_error(serve(file.path(dir, "nothing.pmtiles"), port = 0, open = FALSE), class = "manby_error")
})

test_that("tile_stats reports the tiles' sizes and features", {
  s <- tile_stats(file.path(dir, "fgb", "points.pmtiles"), layers = TRUE, largest = 3)
  expect_true(sum(s$zooms$tiles) > 0)
  expect_equal(nrow(s$largest), 3)
  expect_equal(unique(s$layers$layer), "points")
  expect_true(all(s$layers$features > 0))
  expect_equal(sum(s$layers$tiles), sum(s$zooms$tiles))
})

test_that("serve and the program are not in webR", {
  skip_if_not(webr)
  expect_error(serve(file.path(dir, "fgb", "points.pmtiles")), "does not run in webR")
  expect_error(manby_binary(), "does not run in webR")
})

test_that("command reports can be handled or silenced in R", {
  expect_message(manby("--version"), "^manby ")
  expect_silent(suppressMessages(manby("--version")))
  expect_silent(suppressMessages(manby("--help")))
})

test_that("server addresses are accessible without printing", {
  server <- manby_server(c("http://localhost/", "places: http://localhost/places.json"),
                         function() TRUE, function() NULL)
  expect_identical(server$tilejson[["places"]], "http://localhost/places.json")
  expect_message(print(server), "manby serve at http://localhost/")
  expect_silent(suppressMessages(print(server)))
})

test_that("tile is quiet by default and returns the path invisibly", {
  places <- system.file("extdata", "places.geojson", package = "manby", mustWork = TRUE)
  out <- file.path(dir, "quiet.pmtiles")
  expect_silent(result <- withVisible(tile(places, out, maximum_zoom = 2)))
  expect_false(result$visible)
  expect_identical(result$value, out)
  expect_gt(sum(tile_stats(out)$zooms$tiles), 0)
})

test_that("manby runs built in", {
  skip_if_not(built_in)
  expect_no_error(manby("--version"))
  expect_error(manby("--nothing-like-this"), class = "manby_error")
})
