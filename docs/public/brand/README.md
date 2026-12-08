# Pandra brand assets

These are the canonical Pandra logos. The documentation site and repository README use the same files. Keeping them in the site's public directory avoids a second copy or a synchronization step; [Mermaid uses the same placement](https://github.com/mermaid-js/mermaid/tree/2b1e7f66c2bafcfa2cf5cfe1fdf5db569d7ffddb/docs/public). VitePress copies this directory to `/brand/` without changing filenames.

| Asset | Use |
| --- | --- |
| `pandra-logo-light.svg` | Symbol and wordmark on a light background. |
| `pandra-logo-dark.svg` | Symbol and wordmark on a dark background. |
| `pandra-symbol-light.svg` | Blue-gray gradient symbol on a light background. |
| `pandra-symbol-dark.svg` | Blue-gray gradient symbol on a dark background. |
| `pandra-symbol-mono-light.svg` | Dark single-color symbol for small sizes or one-color output. |
| `pandra-symbol-mono-dark.svg` | Light single-color symbol for small sizes or one-color output. |
| `social-card.svg` | Source for the site's 1200 by 630 social preview, `../og.png`. |

The six logo SVGs are transparent, self-contained, and use outlined text. "Light" and "dark" name the intended background. Use a single-color symbol at 16-24px, and keep the SVG's aspect ratio when resizing it.

The symbol's viewBox is 512 by 512, with visible bounds from (32, 32) to (480, 480). The nucleus and central negative space share center (256, 256); the minimum distance from the nucleus edge to each of the four parts is 43.451877 units. The horizontal logo's viewBox is 740 by 224, containing a 160-unit symbol, a 48-unit gap, and a 100-unit wordmark capital height. Its wordmark uses Mona Sans at weight 600 and width 100, with the original kerning. Do not stretch or move individual parts.

`../favicon.svg` uses the single-color symbol and follows the system's light or dark color scheme. `../favicon.png` and `../favicon.ico` are its 32 by 32 light-background fallbacks. `../apple-touch-icon.png` uses the gradient symbol on an opaque light background at 180 by 180. To regenerate the PNGs and ICO with librsvg installed:

```sh
pnpm docs:brand
```

The wordmark was outlined from [Mona Sans](https://github.com/google/fonts/tree/cc39c4c2c304bc368c9b7c311ea2bcc6013299fe/ofl/monasans). The font source SHA-256 is `fd6e79634b5ae804a45aac7e2e3c2a325b41291fba59034f4732b0135b8475b3`. Its SIL Open Font License is included in [Mona-Sans-OFL.txt](Mona-Sans-OFL.txt).

The [upstream license](https://raw.githubusercontent.com/google/fonts/cc39c4c2c304bc368c9b7c311ea2bcc6013299fe/ofl/monasans/OFL.txt) has SHA-256 `9261dcb61fb5e3c587d50d7a9fdae12bc7422d8822d7ac06b8f34550479575de`; the included copy has trailing whitespace removed.
