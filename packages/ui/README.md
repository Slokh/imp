# imp UI

Hex is a tiny UI kit for tools, guides, games, and other things friends make together, and for imp's own pages. Its frame is black, white and gray with big corners, no borders or shadows, and plain labels; the color comes from what people made. Semantic tokens and no framework. Keep the main action obvious, lead with the thing people opened, and make shared actions the point where they sign in.

## Use the kit

On an Imprint:

```html
<link rel="stylesheet" href="/imp.css">
<body class="imp-ui">
  <main class="imp-page imp-stack">
    <p class="imp-label">Group utility</p>
    <h1 class="imp-title">Find a time</h1>
    <button class="imp-button" type="button">Save choice</button>
  </main>
</body>
```

In another workspace, depend on `@imp/ui` and import `@imp/ui/imp.css` (or serve the adjacent `.woff2` files alongside the stylesheet). Text uses local Inter with a system fallback and never needs a CDN. The kit has no JavaScript. Keep classes and native semantics together: a button does an action, an anchor navigates, a radio group chooses one option, and a dialog gets a heading and a close control.

For a Discord Activity, serve the same CSS from the Activity's mapped origin, not from a CDN. Keep game controls, shared-state decisions, and Discord authentication out of the style package.

- **Foundations:** `.imp-ui` on the body opts in. Dark is the default, except in an Imprint whose look has light paper; set `data-imp-theme` to `light` or `dark` on the same element to choose. The page's own background, text color and font win over the kit's. Use named color, type, space, and radius tokens rather than per-page hex values: `canvas`, `surface` and `raised` separate things by fill, `accent` is the ink of the theme and marks the main action or the current choice, and `viz-1` to `viz-5` are the bright colors. If you use a nested theme, put `.imp-scope` on the themed region to paint its canvas and text.
- **Layout and type:** `.imp-page` sets readable width, `.imp-stack` spaces vertically, `.imp-row` wraps actions, and `.imp-grid` makes flexible groups. Use `.imp-title` for headings, `.imp-display` sparingly, and `.imp-mono` for code. Use `.imp-prose` for readable articles and guides.
- **Actions and inputs:** `.imp-button` is primary; use `data-variant="secondary"` or `quiet` alongside it. `.imp-field` holds a label, `.imp-input`, and an optional `.imp-hint` connected by `aria-describedby`. For discrete choices, use a radio and label inside each `.imp-choice`; use a labeled `.imp-range` with a visible value for a range. Don't remove focus indicators.
- **Feedback and status:** Use `.imp-badge` for short status, `.imp-note` for instructions and errors, `.imp-card` for a group, and `.imp-empty` to explain what's missing and how to start. Reserve `data-tone="raised"` on a card for a single focal surface, not every section. `.imp-scoreboard` is an ordered list with explicit rank, player, and score. Don't communicate a state by color alone.
- **Voices:** Besides Inter for text, an Imprint can set its name and headings in one display face: `Imp Block` (weight 400; loud), `Imp Round` (800; soft), `Imp Book` (400; literary) or `Imp Pixel` (600; arcade). Pick one, and keep Inter for anything longer than a line.
- **Size:** The same page runs in a 320-pixel phone, a landscape phone, a Discord panel and a full desktop window. Lay out by the space you have (container or viewport queries, `clamp()`, auto-fit grids), not by device, and rearrange for wide frames instead of centering a phone column.
- **Motion:** Keep most changes immediate. Controls honor reduced motion. Don't require sound, hover, or a gesture with no keyboard alternative.

## SVGs, charts, and exported artifacts

`tokens.json` is the portable source. Import `@imp/ui/tokens.json` in a workspace, or read `/imp-tokens.json` from an Imprint. For an exported SVG, resolve a theme to literal colors: use `surface` for the fill, `ink` and `muted` for labels, and keys in `chart.category` for data. Set explicit width and height, label values directly, and add a title and description. Don't use remote fonts, external CSS, or CSS variables in the export. The viewer has an example generated from these same tokens.

## Change the kit

Edit `tokens.json` for shared values and `components.css` for the named classes. From the repo root, run `npm run build` to regenerate CSS and example charts, then `npm test` and `npm run preview`. Check both themes, at phone width and with a keyboard. Keep component state and data in the game or app; keep this package useful without a JS runtime.
