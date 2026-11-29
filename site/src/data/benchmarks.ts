// The benchmark figures, once, for the charts and tables of
// reference/benchmarks and the chart on the landing page: seconds and peak
// resident memory in MB, medians of three runs (the larger inputs, once).

export type Figures = [seconds: number, megabytes: number];

export const runs = {
	points: {
		name: 'Points, dropping the densest as needed',
		options: '-zg --drop-densest-as-needed',
	},
	'points-cluster': {
		name: 'Points, clustered within 10 pixels, values summed',
		options:
			'-zg -r1 --cluster-distance=10 --cluster-densest-as-needed --accumulate-attribute=value:sum',
	},
	'cluster-densest': {
		name: 'Points, clustering the densest as needed',
		options: '-zg --cluster-densest-as-needed',
	},
	'cluster-r1-sum': {
		name: 'Points, clustered at every zoom, values summed',
		options: '-zg -r1 --cluster-densest-as-needed --accumulate-attribute=value:sum',
	},
	'roads-z14': { name: 'Roads to z14', options: '-z14 -Z0 --drop-densest-as-needed' },
	'tracts-z12': { name: 'Tracts to z12', options: '-z12 -Z0 --coalesce-densest-as-needed' },
	tracts: {
		name: 'Tracts, coalescing the densest as needed',
		options: '-zg --coalesce-densest-as-needed',
	},
} as const;

export type Run = keyof typeof runs;
type Pair = { tippecanoe: Figures; manby: Figures };

/** An Apple M5 Max with 18 cores and 128 GB. */
export const macos: Record<Run, Pair> = {
	points: { tippecanoe: [61.4, 2276], manby: [3.1, 1128] },
	'points-cluster': { tippecanoe: [54.4, 1318], manby: [3.57, 1008] },
	'cluster-densest': { tippecanoe: [59.8, 2330], manby: [3.49, 1127] },
	'cluster-r1-sum': { tippecanoe: [87.7, 3443], manby: [7.11, 1450] },
	'roads-z14': { tippecanoe: [11.8, 327], manby: [0.71, 266] },
	'tracts-z12': { tippecanoe: [46.6, 566], manby: [2.98, 478] },
	tracts: { tippecanoe: [24.8, 554], manby: [2.01, 519] },
};

/** A Lenovo Yoga Slim 7x with a Snapdragon X Elite, 12 cores and 32 GB. */
export const linux: Record<Run, Pair> = {
	points: { tippecanoe: [88.5, 1088], manby: [5.56, 1187] },
	'points-cluster': { tippecanoe: [82.5, 1028], manby: [5.54, 1080] },
	'cluster-densest': { tippecanoe: [89.6, 1165], manby: [6.08, 1199] },
	'cluster-r1-sum': { tippecanoe: [133.6, 1498], manby: [11.63, 1516] },
	'roads-z14': { tippecanoe: [59.0, 240], manby: [1.23, 339] },
	'tracts-z12': { tippecanoe: [196.8, 456], manby: [5.26, 500] },
	tracts: { tippecanoe: [36.1, 451], manby: [3.6, 522] },
};

/** With --memory-budget=1G for manby, once each. */
export const larger: { name: string; system: string; tippecanoe: Figures; manby: Figures }[] = [
	{ name: '40 million points', system: 'macOS', tippecanoe: [652, 10206], manby: [79, 1139] },
	{ name: '40 million points', system: 'Linux', tippecanoe: [1025, 6379], manby: [121, 1188] },
	{ name: 'The tracts 20 times over', system: 'macOS', tippecanoe: [564, 4810], manby: [137, 1022] },
	{ name: 'The tracts 20 times over', system: 'Linux', tippecanoe: [854, 3730], manby: [269, 1206] },
];

/** On the Mac, manby (--as-needed-per-tile) compared with tylertoo 0.9.2 on Hilbert-sorted GeoParquet. */
export const tylertoo: { name: string; tylertoo: Figures; manby: Figures }[] = [
	{ name: 'Points to z6, dropping the densest as needed', tylertoo: [1.93, 1187], manby: [1.36, 1038] },
	{ name: 'Roads to z14, dropping the densest as needed', tylertoo: [1.16, 710], manby: [0.62, 468] },
	{ name: 'Tracts to z12', tylertoo: [1.74, 1343], manby: [1.7, 705] },
	{ name: 'Tracts to z7, coalescing the densest as needed', tylertoo: [0.59, 1020], manby: [0.63, 700] },
];

/** manby join against tile-join 2.82.0, medians of three runs. */
export const join: { name: string; system: string; tileJoin: Figures; manby: Figures }[] = [
	{ name: 'Copy to PMTiles', system: 'macOS', tileJoin: [21.9, 589], manby: [0.63, 161] },
	{ name: 'Copy to PMTiles', system: 'Linux', tileJoin: [24.2, 461], manby: [1.17, 196] },
	{ name: 'Copy to MBTiles', system: 'macOS', tileJoin: [16.6, 560], manby: [1.19, 380] },
	{ name: 'Copy to MBTiles', system: 'Linux', tileJoin: [20.4, 463], manby: [1.36, 383] },
	{ name: 'Join a CSV', system: 'macOS', tileJoin: [22.6, 652], manby: [1.09, 296] },
	{ name: 'Join a CSV', system: 'Linux', tileJoin: [25.9, 556], manby: [2.1, 327] },
	{ name: 'Merge to PMTiles', system: 'macOS', tileJoin: [1.2, 701], manby: [0.38, 269] },
	{ name: 'Merge to PMTiles', system: 'Linux', tileJoin: [1.62, 573], manby: [0.78, 269] },
	{ name: 'Merge to MBTiles', system: 'macOS', tileJoin: [1.15, 707], manby: [0.4, 273] },
	{ name: 'Merge to MBTiles', system: 'Linux', tileJoin: [1.51, 567], manby: [0.76, 274] },
	{ name: 'Overzoom', system: 'macOS', tileJoin: [3.87, 592], manby: [0.39, 182] },
	{ name: 'Overzoom', system: 'Linux', tileJoin: [5.99, 440], manby: [0.64, 231] },
];

export type Program = { key: string; label: string; tone: 'manby' | 'other' };

export type Chart = {
	title: string;
	/** Which of the two figures the bars show. */
	measure: 'time' | 'memory';
	programs: Program[];
	rows: { label: string; values: Record<string, Figures> }[];
	/** Show how many times faster manby is than the other program. */
	speedup?: boolean;
};

const againstTippecanoe: Program[] = [
	{ key: 'manby', label: 'manby', tone: 'manby' },
	{ key: 'tippecanoe', label: 'tippecanoe', tone: 'other' },
];

const fromRuns = (figures: Record<Run, Pair>) =>
	(Object.keys(runs) as Run[]).map((k) => ({ label: runs[k].name, values: figures[k] }));

const againstTileJoin: Program[] = [
	{ key: 'manby', label: 'manby join', tone: 'manby' },
	{ key: 'tileJoin', label: 'tile-join', tone: 'other' },
];

const largerRows = larger.map((r) => ({
	label: `${r.name}, ${r.system}`,
	values: { manby: r.manby, tippecanoe: r.tippecanoe },
}));

const tylertooRows = tylertoo.map((r) => ({
	label: r.name,
	values: { manby: r.manby, tylertoo: r.tylertoo },
}));

const joinRows = join.map((r) => ({
	label: `${r.name}, ${r.system}`,
	values: { manby: r.manby, tileJoin: r.tileJoin },
}));

export const charts = {
	macosTime: {
		title: 'Seconds to make each tileset, on macOS',
		measure: 'time',
		programs: againstTippecanoe,
		rows: fromRuns(macos),
		speedup: true,
	},
	macosMemory: {
		title: 'Peak memory in MB, on macOS',
		measure: 'memory',
		programs: againstTippecanoe,
		rows: fromRuns(macos),
	},
	linuxTime: {
		title: 'Seconds to make each tileset, on Linux',
		measure: 'time',
		programs: againstTippecanoe,
		rows: fromRuns(linux),
		speedup: true,
	},
	linuxMemory: {
		title: 'Peak memory in MB, on Linux',
		measure: 'memory',
		programs: againstTippecanoe,
		rows: fromRuns(linux),
	},
	largerTime: {
		title: 'Seconds, with a 1 GB memory budget for manby',
		measure: 'time',
		programs: againstTippecanoe,
		rows: largerRows,
		speedup: true,
	},
	largerMemory: {
		title: 'Peak memory in MB, with a 1 GB memory budget for manby',
		measure: 'memory',
		programs: againstTippecanoe,
		rows: largerRows,
	},
	tylertooTime: {
		title: 'Seconds to make each tileset, on macOS',
		measure: 'time',
		programs: [
			{ key: 'manby', label: 'manby (--as-needed-per-tile)', tone: 'manby' },
			{ key: 'tylertoo', label: 'tylertoo 0.9.2', tone: 'other' },
		],
		rows: tylertooRows,
	},
	tylertooMemory: {
		title: 'Peak memory in MB, on macOS',
		measure: 'memory',
		programs: [
			{ key: 'manby', label: 'manby (--as-needed-per-tile)', tone: 'manby' },
			{ key: 'tylertoo', label: 'tylertoo 0.9.2', tone: 'other' },
		],
		rows: tylertooRows,
	},
	joinTime: {
		title: 'Seconds to join or copy each tileset',
		measure: 'time',
		programs: againstTileJoin,
		rows: joinRows,
		speedup: true,
	},
	joinMemory: {
		title: 'Peak memory in MB',
		measure: 'memory',
		programs: againstTileJoin,
		rows: joinRows,
	},
} satisfies Record<string, Chart>;
