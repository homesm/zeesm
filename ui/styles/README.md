# UI styles

The web UI has a light and a dark appearance and a set of styles. Each person chooses under **User settings → Appearance**, and the choice is saved in their settings on the gateway: *Match this device* (the default; follows the operating system or browser setting and changes live), *Light* or *Dark*, plus a style.

| Style | File | What it changes |
| --- | --- | --- |
| Standard | none (built into the main stylesheet) | The usual zeesm look, light and dark |
| High contrast | `contrast.css` | Stronger text, borders and focus outlines, light and dark |
| Compact | `compact.css` | Smaller text, spacing and corners; standard colors |
| Home Assistant style | `home-assistant.css` | Rounded raised cards, light-blue accents, Roboto where installed and neutral grey dark mode, similar to Home Assistant |
| Zigbee2MQTT style | `zigbee2mqtt.css` | A dark navigation bar, bordered cards and blue buttons, similar to Zigbee2MQTT |

A style is a plain CSS file. The build turns each `ui/styles/<id>.css` into one hash-named asset, and a browser downloads it only when that style is selected. Nothing runs on the gateway for styles; they are static files like the rest of the UI package.

## How it works

`ui/src/tokens.css` defines every color, font, border width, corner radius and main spacing as a CSS variable on `:root`, with the light values under `:root[data-theme=light]`. The rest of the stylesheet uses only these variables. `boot.js` runs as a small blocking script in `<head>` before the first paint: it sets `data-theme="light|dark"` and, for a non-standard style, `data-style="<id>"` on `<html>` and adds that style's stylesheet. It is an external script, so the Content Security Policy keeps `script-src 'self'` and `style-src 'self'` without `'unsafe-inline'`.

## Adding a style

1. Create `ui/styles/<id>.css`, where `<id>` is lower-case letters, digits and dashes (not `classic`). The file name is the style's name in the list.
2. Set variables, not new layouts:

   ```css
   /* Ocean: blue-green colors. */
   :root[data-style=ocean]{ --radius:4px; --font:Georgia,serif; }          /* both modes */
   :root[data-style=ocean][data-theme=dark]{ --bg:#06171c; --accent:#5eead4; }
   :root[data-style=ocean][data-theme=light]{ --bg:#f2fbfa; --accent:#0f766e; }
   ```

   A style may also recolor one area by redefining variables there, such as `:root[data-style=ocean][data-theme=light] aside{...}` for the navigation sidebar; the contrast check covers sidebar overrides. Put colors in the `[data-theme=dark]` and `[data-theme=light]` blocks. Those selectors outrank the standard values in either mode, whatever order the files load in. Any variable a style leaves out keeps its standard value.
3. A style cannot use `@import` or `url()`: it is limited to 64 KiB and cannot load fonts, images or other files. Use fonts that are already installed on the viewer's device.
4. Run `node scripts/contrast.mjs` in `ui/`. It checks text (4.5:1) and focus outlines, status dots and map symbols (3:1) for every style in both modes, and also field borders for the high-contrast style.
5. Run `npm run build` and install the new UI package as usual.

Styles that resemble another product copy its feel only: no code, assets, font files or logos.

## Status badges

Pages mark states with one badge style. `badge` alone is neutral grey; `success` is green (running, live, verified), `warning` amber (starting, stopping, connecting, checkup advice), `danger` red (failed, unreachable) and `tip` uses the accent color. Add `status` for a live state: it puts a dot in the badge's color before the text. The colors are `--success`, `--warning`, `--error` and `--accent-text` on `--badge-bg`, with `--border-success`, `--border-warning`, `--border-danger` and `--border-accent` as the outline, so a style recolors badges by setting those variables and the contrast check covers them. In the UI code, `statusClass(tone)` in `ui/src/labels.ts` builds the class, and `networkStateTone(state)` maps network states to tones.

## Variables

These names are stable. New screens use them instead of fixed colors or sizes.

| Group | Variables |
| --- | --- |
| Type and shape | `--font`, `--font-size`, `--border-width`, `--focus-width`, `--radius`, `--radius-md`, `--radius-lg` |
| Spacing | `--control-padding` (buttons), `--field-padding` (inputs, selects), `--nav-padding`, `--panel-padding`, `--cell-padding` (tables), `--row-padding` (device list), `--workspace-padding` |
| Backgrounds | `--bg` (page), `--bg-sidebar`, `--surface` (panels, cards), `--surface-raised` (tiles inside panels), `--surface-sunken` (code), `--field`, `--control`, `--control-hover`, `--selected`, `--row-hover`, `--badge-bg`, `--icon-bg`, `--notice-bg`, `--danger-surface` |
| Borders | `--border`, `--border-strong` (fields, buttons), `--border-accent`, `--border-success`, `--border-warning`, `--border-danger` |
| Text | `--text`, `--text-strong`, `--text-secondary`, `--text-muted`, `--accent` (links, focus outline), `--accent-text`, `--error`, `--success`, `--warning`, `--warning-line` |
| Actions | `--primary`, `--primary-hover`, `--on-primary`, `--danger`, `--danger-hover`, `--on-danger` |
| Status | `--status-ok`, `--status-wait` |
| Switches | `--switch-off`, `--switch-on`, `--switch-knob` |
| Network map | `--map-bg`, `--map-bg-edge`, `--map-link`, `--map-link-active`, `--map-node`, `--map-node-ring`, `--map-coordinator`, `--map-router`, `--map-end-device`, `--map-unknown`, `--map-selected`, `--map-text`, `--map-halo` |
