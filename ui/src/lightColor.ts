// Color arithmetic for the light picker. Pure functions without UI text, so browser tests can
// import them directly. Colors use the sRGB primaries and D65 white; hue and saturation follow
// HSV at full value, which is how the color wheel and swatches are drawn. A light's own gamut
// and hue mapping differ, so on-screen colors are an approximation of the light.
export type Rgb = [number, number, number];
export type HueSaturation = {hue: number; saturation: number};
export type Xy = {x: number; y: number};
export type WarmthRange = {min: number; max: number; step: number};

/** The largest chromaticity coordinate the Color Control cluster encodes (65279/65536). */
export const XY_MAX = 65279 / 65536;
const clamp = (value: number, low: number, high: number) => Math.min(high, Math.max(low, value));

export const kelvinToMired = (kelvin: number) => Math.round(1e6 / kelvin);
/** Kelvin for display, rounded to 10 K. */
export const miredToKelvin = (mired: number) => Math.round(1e6 / mired / 10) * 10;
/** The mired value for a Kelvin choice, clamped to the verified physical range. */
export const miredFor = (kelvin: number, minimum: number, maximum: number) => clamp(kelvinToMired(kelvin), minimum, maximum);
/** Warm-to-cool slider bounds in Kelvin for a mired range. The ends are rounded inward to
 *  10 K steps, so every position converts back to a mired value inside the range. */
export function warmthRange(minimum: number, maximum: number): WarmthRange {
  const low = Math.ceil(1e6 / maximum), high = Math.floor(1e6 / minimum);
  const min = Math.ceil(low / 10) * 10, max = Math.floor(high / 10) * 10;
  return min <= max ? {min, max, step: 10} : {min: low, max: Math.max(low, high), step: 1};
}
/** The slider position that shows a mired value. */
export const warmthPosition = (mired: number, range: WarmthRange) => clamp(Math.round(1e6 / mired / range.step) * range.step, range.min, range.max);

/** Chromaticity of a white of this color temperature on the Planckian locus (cubic
 *  approximation published by Kim et al., valid from 1667 K to 25000 K). */
export function kelvinToXy(kelvin: number): Xy {
  const t = clamp(kelvin, 1667, 25000), t2 = t * t, t3 = t2 * t;
  const x = t <= 4000 ? -0.2661239e9 / t3 - 0.2343589e6 / t2 + 0.8776956e3 / t + 0.17991 : -3.0258469e9 / t3 + 2.1070379e6 / t2 + 0.2226347e3 / t + 0.24039;
  const x2 = x * x, x3 = x2 * x;
  const y = t <= 2222 ? -1.1063814 * x3 - 1.3481102 * x2 + 2.18555832 * x - 0.20219683
    : t <= 4000 ? -0.9549476 * x3 - 1.37418593 * x2 + 2.09137015 * x - 0.16748867
    : 3.081758 * x3 - 5.8733867 * x2 + 3.75112997 * x - 0.37001483;
  return {x, y};
}

const encode = (value: number) => value <= 0.0031308 ? 12.92 * value : 1.055 * Math.pow(value, 1 / 2.4) - 0.055;
const decode = (value: number) => value <= 0.04045 ? value / 12.92 : Math.pow((value + 0.055) / 1.055, 2.4);
/** The brightest displayable sRGB color with this chromaticity (channels 0–1). */
export function xyToRgb({x, y}: Xy): Rgb {
  if (!(y > 0)) return [1, 1, 1];
  const X = x / y, Z = (1 - x - y) / y;
  const linear: Rgb = [3.2406 * X - 1.5372 - 0.4986 * Z, -0.9689 * X + 1.8758 + 0.0415 * Z, 0.0557 * X - 0.204 + 1.057 * Z];
  const top = Math.max(...linear.map(v => Math.max(0, v)));
  if (!(top > 0)) return [1, 1, 1];
  return linear.map(v => encode(Math.max(0, v) / top)) as Rgb;
}
/** Chromaticity of an sRGB color, rounded to four decimals and kept within the encodable range. */
export function rgbToXy(rgb: Rgb): Xy {
  const [r, g, b] = rgb.map(decode);
  const X = 0.4124 * r + 0.3576 * g + 0.1805 * b, Y = 0.2126 * r + 0.7152 * g + 0.0722 * b, Z = 0.0193 * r + 0.1192 * g + 0.9505 * b;
  const sum = X + Y + Z;
  if (!(sum > 0)) return {x: 0.3127, y: 0.329};
  const round = (value: number) => clamp(Math.round(value * 10000) / 10000, 0, XY_MAX);
  return {x: round(X / sum), y: round(Y / sum)};
}
/** HSV at full value: hue in degrees (0–359), saturation in percent (0–100). */
export function hsToRgb({hue, saturation}: HueSaturation): Rgb {
  const s = clamp(saturation, 0, 100) / 100, h = ((hue % 360) + 360) % 360 / 60;
  const channel = (n: number) => { const k = (n + h) % 6; return 1 - s * Math.max(0, Math.min(k, 4 - k, 1)); };
  return [channel(5), channel(3), channel(1)];
}
export function rgbToHs(rgb: Rgb): HueSaturation {
  const top = Math.max(...rgb), bottom = Math.min(...rgb);
  if (!(top > 0)) return {hue: 0, saturation: 0};
  const [r, g, b] = rgb, range = top - bottom;
  let hue = 0;
  if (range > 0) hue = top === r ? ((g - b) / range) % 6 : top === g ? (b - r) / range + 2 : (r - g) / range + 4;
  return {hue: (Math.round(hue * 60) + 360) % 360, saturation: Math.round(range / top * 100)};
}
export const kelvinToRgb = (kelvin: number) => xyToRgb(kelvinToXy(kelvin));
export const css = (rgb: Rgb) => `rgb(${rgb.map(v => Math.round(clamp(v, 0, 1) * 255)).join(' ')})`;

/** Hue and saturation from a point on the wheel, relative to its center and radius. Hue 0 is at
 *  the top and grows clockwise, like a CSS conic gradient; the center is white. */
export function wheelPoint(dx: number, dy: number, radius: number): HueSaturation {
  const distance = radius > 0 ? Math.min(1, Math.hypot(dx, dy) / radius) : 0;
  return {hue: (Math.round(Math.atan2(dx, -dy) * 180 / Math.PI) + 360) % 360, saturation: distance < 0.08 ? 0 : Math.round(distance * 100)};
}
/** Marker position on the wheel in percent of its size. */
export function wheelPosition({hue, saturation}: HueSaturation) {
  const angle = hue * Math.PI / 180, distance = clamp(saturation, 0, 100) / 2;
  return {left: 50 + Math.sin(angle) * distance, top: 50 - Math.cos(angle) * distance};
}
export const WHEEL = 'radial-gradient(closest-side, rgb(255 255 255), rgb(255 255 255 / 0)), conic-gradient(rgb(255 0 0), rgb(255 255 0), rgb(0 255 0), rgb(0 255 255), rgb(0 0 255), rgb(255 0 255), rgb(255 0 0))';
/** The slider track: the whites the slider covers, warm on the left. */
export function warmthTrack(range: WarmthRange) {
  const stops = [0, 1, 2, 3, 4].map(i => css(kelvinToRgb(range.min + (range.max - range.min) * i / 4)));
  return `linear-gradient(to right, ${stops.join(', ')})`;
}

/** Named presets. Whites use color temperature where the light has one. */
export const WHITES = [{key: 'warm', kelvin: 2700}, {key: 'neutral', kelvin: 4000}, {key: 'daylight', kelvin: 6500}] as const;
export const COLORS = [
  {key: 'red', hue: 0, saturation: 100}, {key: 'orange', hue: 30, saturation: 100}, {key: 'yellow', hue: 55, saturation: 100},
  {key: 'green', hue: 120, saturation: 100}, {key: 'turquoise', hue: 175, saturation: 100}, {key: 'blue', hue: 225, saturation: 100},
  {key: 'purple', hue: 275, saturation: 100}, {key: 'pink', hue: 330, saturation: 55},
] as const;
/** The plain color name for a hue and saturation. */
export function hueName({hue, saturation}: HueSaturation) {
  if (saturation < 12) return 'white';
  const h = ((hue % 360) + 360) % 360;
  return h < 15 || h >= 345 ? 'red' : h < 42 ? 'orange' : h < 70 ? 'yellow' : h < 160 ? 'green' : h < 195 ? 'turquoise' : h < 255 ? 'blue' : h < 295 ? 'purple' : 'pink';
}
/** The plain name for a white of this temperature. */
export const whiteName = (kelvin: number) => kelvin < 3300 ? 'warm' : kelvin < 5000 ? 'neutral' : 'daylight';
