# zeesm website

A small static website that explains zeesm to non-technical readers. Open `index.html` in a browser; no server, build step, external script or font is needed.

`script.js` adds the motion and interactive parts: scroll reveals, the hero mesh, count-up numbers, screenshot zoom, the channel explorer, the backup-coordinator demo and the example assistant chat. The pages read fully without it, and visitors who ask their system for reduced motion get no animation.

| Page | Content |
| --- | --- |
| `index.html` | Overview, highlights and a screenshot tour |
| `features.html` | Each feature in plain English, with screenshots and diagrams |
| `how-it-works.html` | Diagrams, and how the memory figures were measured |

## Sources

- Screenshots in `img/*.png` were taken view-only from the web UI of the hardware instance on `127.0.0.1:8090` (zeesm 0.1.0, release build, two networks on an SMLIGHT SLZB-Ultima3) on 2026-10-07, with a headless Chromium. Coordinator network addresses, radio addresses, extended PAN IDs and the build ID in the footers are painted over with grey bars; no keys, passwords or tokens are shown. The style screenshot changed only that browser's saved style, not the gateway. `img/channel-analyzer.png` and `img/channel-scan.png` show one standard (about 2 s) scan of the Garden network's radio, run on 2026-10-07; both networks kept running.
- Memory figures come from the RAM review follow-up in [Resource efficiency](../docs/resource-efficiency.md#ram-review-follow-up): release build, API only, simulated devices with twelve reported values, one repetition per size, 5 s warm-up, 30 s reports-only window (median), 1 s command window; case elapsed times 36.5, 36.7 and 39.1 s (112.3 s in total); 928 s build time, not part of the cases. The 30 MiB gateway figure is the Diagnostics screen in `img/diagnostics-memory.png`.
- Feature descriptions follow [Implementation status](../docs/implementation-status.md) and the linked specifications. Features validated only against emulators are described by what they do, without hardware-test claims.
- The site describes zeesm's own features only and makes no comparison with other Zigbee software. Diagrams are original SVG files in `img/`.

Update the screenshots and figures when the product changes.
