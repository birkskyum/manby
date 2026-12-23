// @ts-check
import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';
import tailwindcss from '@tailwindcss/vite';

// Served by GitHub Pages from the manby repository; with a domain of its
// own, `site` becomes that domain and `base` goes.
const site = 'https://birkskyum.github.io';
const base = '/manby';

// The social card, made by og/render.sh from og/card.html. Crawlers need
// its address in full.
const card = [
	{ tag: 'meta', attrs: { property: 'og:image', content: `${site}${base}/og.png` } },
	{ tag: 'meta', attrs: { property: 'og:image:width', content: '2400' } },
	{ tag: 'meta', attrs: { property: 'og:image:height', content: '1260' } },
	{
		tag: 'meta',
		attrs: {
			property: 'og:image:alt',
			content: 'manby, 10 to 20 times faster than tippecanoe. Same options, same tiles, less memory. Tiling 4 million points takes tippecanoe 61.4 seconds and manby 3.10.',
		},
	},
	{ tag: 'meta', attrs: { name: 'twitter:image', content: `${site}${base}/og.png` } },
];

export default defineConfig({
	site,
	base,
	integrations: [
		starlight({
			title: 'manby',
			description:
				'Builds vector tilesets from geographic features. The same tiles as tippecanoe, ten to twenty times faster.',
			social: [{ icon: 'github', label: 'GitHub', href: 'https://github.com/birkskyum/manby' }],
			head: card,
			// global.css first: its @layer order has to come before any other
			// stylesheet names a layer, or Tailwind's base resets win.
			customCss: ['./src/styles/global.css', '@fontsource-variable/inter'],
			components: { SiteTitle: './src/components/SiteTitle.astro' },
			expressiveCode: {
				themes: ['github-dark', 'github-light'],
				styleOverrides: { borderRadius: '0.75rem' },
			},
			sidebar: [
				{ label: 'Why manby?', slug: 'why' },
				{ label: 'Getting started', slug: 'getting-started' },
				{
					label: 'Tiling',
					items: [
						{ label: 'Inputs larger than memory', slug: 'guides/memory' },
						{ label: 'Incremental builds', slug: 'guides/updates' },
						{ label: 'Builds split across machines', slug: 'guides/shards' },
						{ label: 'Fitting each tile on its own', slug: 'guides/per-tile' },
						{ label: 'Tiles in another CRS', slug: 'guides/tile-grids' },
						{ label: 'H3 hexagons and categories', slug: 'guides/h3' },
						{ label: 'Clusters as MapLibre makes them', slug: 'guides/supercluster' },
					],
				},
				{
					label: 'Formats and storage',
					items: [
						{ label: 'GeoParquet, Arrow and object storage', slug: 'guides/geoparquet' },
						{ label: 'Shapefile, GeoPackage and GDAL', slug: 'guides/other-formats' },
						{ label: 'MapLibre Tiles', slug: 'guides/mlt' },
					],
				},
				{
					label: 'Tools',
					items: [
						{ label: 'Joining tilesets', slug: 'guides/join' },
						{ label: "tippecanoe's other programs", slug: 'guides/programs' },
						{ label: 'Looking at tilesets', slug: 'guides/serve' },
					],
				},
				{
					label: 'From code',
					items: [
						{ label: 'From Python', slug: 'guides/python' },
						{ label: 'From R', slug: 'guides/r' },
						{ label: 'From Rust', slug: 'guides/rust' },
					],
				},
				{
					label: 'Reference',
					items: [
						{ label: 'Benchmarks', slug: 'reference/benchmarks' },
						{ label: 'How it works', slug: 'reference/how' },
						{ label: "manby's own options", slug: 'reference/options' },
						{ label: 'Differences from tippecanoe', slug: 'reference/differences' },
						{ label: 'Changelog', slug: 'reference/changelog' },
					],
				},
			],
		}),
	],
	vite: {
		plugins: [tailwindcss()],
		// the changelog page shows the repository's CHANGELOG.md
		server: { fs: { allow: ['..'] } },
	},
});
