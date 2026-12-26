/**
 * LarpManager — Aave Glass-inspired Optical Liquid Glass Engine
 *
 * Implements:
 * 1. Dynamic Canvas displacement map generation using 4-way quadrant symmetry
 *    (calculates only the top-left quadrant and mirrors R/G vectors to the
 *    other 3 quadrants; neutral #808000 outside the rounded-rect lens).
 * 2. Geometry-keyed cache so simple lens movements reuse the existing map
 *    without regenerating it (exposes `cacheHits` and `regenerations`).
 * 3. SVG <filter> pipeline with <feImage> + <feDisplacementMap> + subtle
 *    chromatic dispersion (<feColorMatrix> + <feOffset> + <feBlend>) +
 *    optional <feGaussianBlur>.
 * 4. Directional specular reflections, edge highlights, and spring physics
 *    respecting `prefers-reduced-motion`.
 * 5. All 14 configurable properties:
 *    width, height, borderRadius, refractionScale, depth, curvature, splay,
 *    chromaticAberration, blur, glow, edgeHighlight, specularAngle, tint, opacity.
 */

const SVG_NS = "http://www.w3.org/2000/svg";

export const DEFAULT_GLASS_CONFIG = Object.freeze({
  width: 260,
  height: 150,
  borderRadius: 28,
  refractionScale: 34,
  depth: 0.65,
  curvature: 1.6,
  splay: 0.25,
  chromaticAberration: 2.2,
  blur: 1.2,
  glow: 0.45,
  edgeHighlight: 0.72,
  specularAngle: 132,
  tint: "#d8e4ff",
  opacity: 0.16,
});

export const GLASS_BOUNDS = Object.freeze({
  width: { min: 64, max: 520, step: 2, unit: "px" },
  height: { min: 44, max: 360, step: 2, unit: "px" },
  borderRadius: { min: 0, max: 120, step: 1, unit: "px" },
  refractionScale: { min: 0, max: 90, step: 1, unit: "px" },
  depth: { min: 0.05, max: 1.5, step: 0.05, unit: "" },
  curvature: { min: 0.4, max: 4.0, step: 0.1, unit: "" },
  splay: { min: -0.6, max: 0.8, step: 0.05, unit: "" },
  chromaticAberration: { min: 0, max: 8, step: 0.2, unit: "px" },
  blur: { min: 0, max: 12, step: 0.2, unit: "px" },
  glow: { min: 0, max: 1, step: 0.05, unit: "" },
  edgeHighlight: { min: 0, max: 1, step: 0.05, unit: "" },
  specularAngle: { min: 0, max: 360, step: 1, unit: "°" },
  opacity: { min: 0, max: 0.55, step: 0.01, unit: "" },
});

function clamp(v, lo, hi) {
  return Math.max(lo, Math.min(hi, v));
}

function hexToRgb(hex) {
  const clean = String(hex || "#ffffff").replace("#", "").trim();
  const full =
    clean.length === 3
      ? clean
          .split("")
          .map((c) => c + c)
          .join("")
      : clean.padEnd(6, "f").slice(0, 6);
  const n = parseInt(full, 16);
  if (Number.isNaN(n)) return { r: 216, g: 228, b: 255 };
  return { r: (n >> 16) & 255, g: (n >> 8) & 255, b: n & 255 };
}

/**
 * Signed distance function for a rounded rectangle centered at (0, 0)
 * with half-extents (hx, hy) and corner radius r.
 * Returns negative inside, 0 on boundary, positive outside.
 */
function sdRoundedBox(px, py, hx, hy, r) {
  const qx = Math.abs(px) - (hx - r);
  const qy = Math.abs(py) - (hy - r);
  const ox = Math.max(qx, 0);
  const oy = Math.max(qy, 0);
  return Math.hypot(ox, oy) + Math.min(Math.max(qx, qy), 0) - r;
}

/**
 * 2D Spring Physics helper (respects prefers-reduced-motion).
 */
export class Spring2D {
  constructor(x = 0, y = 0, stiffness = 260, damping = 26) {
    this.x = x;
    this.y = y;
    this.tx = x;
    this.ty = y;
    this.vx = 0;
    this.vy = 0;
    this.stiffness = stiffness;
    this.damping = damping;
    this._raf = 0;
    this._lastTs = 0;
    this._onUpdate = null;
    this._reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)");
  }

  setTarget(tx, ty, onUpdate) {
    this.tx = tx;
    this.ty = ty;
    this._onUpdate = onUpdate || this._onUpdate;
    if (this._reducedMotion.matches) {
      this.x = tx;
      this.y = ty;
      this.vx = 0;
      this.vy = 0;
      if (this._onUpdate) this._onUpdate(this.x, this.y, 0, 0);
      return;
    }
    if (!this._raf) {
      this._lastTs = performance.now();
      this._raf = requestAnimationFrame((ts) => this._step(ts));
    }
  }

  snap(x, y) {
    if (this._raf) {
      cancelAnimationFrame(this._raf);
      this._raf = 0;
    }
    this.x = this.tx = x;
    this.y = this.ty = y;
    this.vx = this.vy = 0;
  }

  _step(ts) {
    const dt = Math.min(0.032, Math.max(0.001, (ts - this._lastTs) / 1000));
    this._lastTs = ts;

    const fx = (this.tx - this.x) * this.stiffness - this.vx * this.damping;
    const fy = (this.ty - this.y) * this.stiffness - this.vy * this.damping;

    this.vx += fx * dt;
    this.vy += fy * dt;
    this.x += this.vx * dt;
    this.y += this.vy * dt;

    if (this._onUpdate) this._onUpdate(this.x, this.y, this.vx, this.vy);

    const settled =
      Math.abs(this.tx - this.x) < 0.15 &&
      Math.abs(this.ty - this.y) < 0.15 &&
      Math.abs(this.vx) < 0.5 &&
      Math.abs(this.vy) < 0.5;

    if (settled) {
      this.x = this.tx;
      this.y = this.ty;
      this.vx = 0;
      this.vy = 0;
      this._raf = 0;
      if (this._onUpdate) this._onUpdate(this.x, this.y, 0, 0);
    } else {
      this._raf = requestAnimationFrame((nextTs) => this._step(nextTs));
    }
  }
}

/**
 * Shared displacement map cache keyed by geometry parameters.
 */
const displacementCache = new Map();
let globalCacheHits = 0;
let globalRegenerations = 0;

export function getDisplacementStats() {
  return {
    cacheHits: globalCacheHits,
    regenerations: globalRegenerations,
    cacheSize: displacementCache.size,
  };
}

/**
 * Generates an RGBA displacement map using 4-way quadrant symmetry.
 * - Red channel (R): horizontal displacement (128 = neutral, <128 left, >128 right)
 * - Green channel (G): vertical displacement (128 = neutral, <128 up, >128 down)
 * - Outside lens: neutral (128, 128, 128, 255)
 *
 * Returns `{ dataUrl, canvas, width, height, cached }`.
 */
export function generateDisplacementMap({
  width,
  height,
  borderRadius,
  depth,
  curvature,
  splay,
}) {
  const w = Math.max(32, Math.round(width));
  const h = Math.max(32, Math.round(height));
  const r = clamp(Math.round(borderRadius), 0, Math.floor(Math.min(w, h) / 2));
  const d = Number(depth).toFixed(2);
  const c = Number(curvature).toFixed(2);
  const s = Number(splay).toFixed(2);
  const key = `${w}x${h}_r${r}_d${d}_c${c}_s${s}`;

  const existing = displacementCache.get(key);
  if (existing) {
    globalCacheHits += 1;
    return { ...existing, cached: true };
  }

  globalRegenerations += 1;
  const canvas = document.createElement("canvas");
  canvas.width = w;
  canvas.height = h;
  const ctx = canvas.getContext("2d", { willReadFrequently: false });
  const img = ctx.createImageData(w, h);
  const data = img.data;

  const hx = w / 2;
  const hy = h / 2;
  const halfW = Math.ceil(w / 2);
  const halfH = Math.ceil(h / 2);
  const bevelBand = Math.max(6, Math.min(hx, hy) * clamp(depth, 0.08, 1.4));
  const curvPow = clamp(curvature, 0.35, 4.5);
  const splayAmt = clamp(splay, -0.6, 0.8);

  // Compute ONLY top-left quadrant (0..halfW, 0..halfH) and mirror to all 4 quadrants.
  for (let y = 0; y < halfH; y++) {
    const py = y + 0.5 - hy; // negative (top half)
    const mirrorY = h - 1 - y;

    for (let x = 0; x < halfW; x++) {
      const px = x + 0.5 - hx; // negative (left half)
      const mirrorX = w - 1 - x;

      const dist = sdRoundedBox(px, py, hx - 1, hy - 1, Math.max(0, r - 1));

      let dx = 0;
      let dy = 0;

      if (dist < 0) {
        // Distance inward from the lens rim (0 at edge, positive toward center)
        const inward = -dist;
        // Normalized rim factor: 1.0 at the outer rim, 0.0 in the flat center
        const t = clamp(1 - inward / bevelBand, 0, 1);

        if (t > 0.0005) {
          // Progressive optical curvature: stable center, stronger bending near rim
          const mag = Math.pow(t, curvPow) * (1 + splayAmt * (1 - t));

          // Surface normal from SDF finite difference
          const eps = 0.75;
          const nx =
            sdRoundedBox(px + eps, py, hx - 1, hy - 1, Math.max(0, r - 1)) -
            sdRoundedBox(px - eps, py, hx - 1, hy - 1, Math.max(0, r - 1));
          const ny =
            sdRoundedBox(px, py + eps, hx - 1, hy - 1, Math.max(0, r - 1)) -
            sdRoundedBox(px, py - eps, hx - 1, hy - 1, Math.max(0, r - 1));
          const len = Math.hypot(nx, ny) || 1;

          // Refract light inward along surface normal (convex liquid glass rim)
          dx = (nx / len) * mag;
          dy = (ny / len) * mag;
        }
      }

      // Encode [-1, 1] into [0, 255] with 128 = neutral
      const rTL = clamp(Math.round(128 + dx * 127), 0, 255);
      const gTL = clamp(Math.round(128 + dy * 127), 0, 255);
      const rTR = clamp(Math.round(128 - dx * 127), 0, 255);
      const gBL = clamp(Math.round(128 - dy * 127), 0, 255);

      // Top-left (x, y)
      const iTL = (y * w + x) * 4;
      data[iTL] = rTL;
      data[iTL + 1] = gTL;
      data[iTL + 2] = 128;
      data[iTL + 3] = 255;

      // Top-right (mirrorX, y)
      if (mirrorX !== x) {
        const iTR = (y * w + mirrorX) * 4;
        data[iTR] = rTR;
        data[iTR + 1] = gTL;
        data[iTR + 2] = 128;
        data[iTR + 3] = 255;
      }

      // Bottom-left (x, mirrorY)
      if (mirrorY !== y) {
        const iBL = (mirrorY * w + x) * 4;
        data[iBL] = rTL;
        data[iBL + 1] = gBL;
        data[iBL + 2] = 128;
        data[iBL + 3] = 255;
      }

      // Bottom-right (mirrorX, mirrorY)
      if (mirrorX !== x && mirrorY !== y) {
        const iBR = (mirrorY * w + mirrorX) * 4;
        data[iBR] = rTR;
        data[iBR + 1] = gBL;
        data[iBR + 2] = 128;
        data[iBR + 3] = 255;
      }
    }
  }

  ctx.putImageData(img, 0, 0);
  const entry = {
    dataUrl: canvas.toDataURL("image/png"),
    canvas,
    width: w,
    height: h,
    key,
  };

  // Bound cache size to avoid unbounded memory growth
  if (displacementCache.size > 48) {
    const oldestKey = displacementCache.keys().next().value;
    displacementCache.delete(oldestKey);
  }
  displacementCache.set(key, entry);
  return { ...entry, cached: false };
}

/**
 * Reusable LiquidGlass optical lens controller.
 * Creates/manages an SVG <filter> with <feDisplacementMap> and chromatic
 * dispersion, and applies optical styling (specular reflection, edge highlight,
 * glow, tint, opacity) to a lens element.
 */
export class LiquidGlass {
  constructor(id, config = {}) {
    this.id = id;
    this.filterId = `lg-filter-${id}`;
    this.config = { ...DEFAULT_GLASS_CONFIG, ...config };
    this._svgRoot = this._ensureSvgDefs();
    this._filterEl = null;
    this._lastMap = null;
    this._buildFilter();
  }

  _ensureSvgDefs() {
    let svg = document.getElementById("lg-svg-defs-host");
    if (!svg) {
      svg = document.createElementNS(SVG_NS, "svg");
      svg.setAttribute("id", "lg-svg-defs-host");
      svg.setAttribute("width", "0");
      svg.setAttribute("height", "0");
      svg.setAttribute("aria-hidden", "true");
      svg.style.position = "fixed";
      svg.style.left = "-9999px";
      svg.style.top = "-9999px";
      svg.style.pointerEvents = "none";
      const defs = document.createElementNS(SVG_NS, "defs");
      svg.appendChild(defs);
      document.body.appendChild(svg);
    }
    return svg.querySelector("defs");
  }

  _buildFilter() {
    const existing = document.getElementById(this.filterId);
    if (existing) existing.remove();

    const filter = document.createElementNS(SVG_NS, "filter");
    filter.setAttribute("id", this.filterId);
    filter.setAttribute("x", "-8%");
    filter.setAttribute("y", "-8%");
    filter.setAttribute("width", "116%");
    filter.setAttribute("height", "116%");
    filter.setAttribute("color-interpolation-filters", "sRGB");

    this._feImage = document.createElementNS(SVG_NS, "feImage");
    this._feImage.setAttribute("result", "dispMap");
    this._feImage.setAttribute("preserveAspectRatio", "none");

    this._feBlur = document.createElementNS(SVG_NS, "feGaussianBlur");
    this._feBlur.setAttribute("in", "SourceGraphic");
    this._feBlur.setAttribute("result", "blurredSrc");

    // Primary displacement (G channel reference)
    this._feDisp = document.createElementNS(SVG_NS, "feDisplacementMap");
    this._feDisp.setAttribute("in", "blurredSrc");
    this._feDisp.setAttribute("in2", "dispMap");
    this._feDisp.setAttribute("xChannelSelector", "R");
    this._feDisp.setAttribute("yChannelSelector", "G");
    this._feDisp.setAttribute("result", "refractedBase");

    // Chromatic dispersion: subtle R/B channel split
    this._feDispR = document.createElementNS(SVG_NS, "feDisplacementMap");
    this._feDispR.setAttribute("in", "blurredSrc");
    this._feDispR.setAttribute("in2", "dispMap");
    this._feDispR.setAttribute("xChannelSelector", "R");
    this._feDispR.setAttribute("yChannelSelector", "G");
    this._feDispR.setAttribute("result", "dispR");

    this._feMatR = document.createElementNS(SVG_NS, "feColorMatrix");
    this._feMatR.setAttribute("in", "dispR");
    this._feMatR.setAttribute("type", "matrix");
    this._feMatR.setAttribute("values", "1 0 0 0 0  0 0 0 0 0  0 0 0 0 0  0 0 0 1 0");
    this._feMatR.setAttribute("result", "chanR");

    this._feMatG = document.createElementNS(SVG_NS, "feColorMatrix");
    this._feMatG.setAttribute("in", "refractedBase");
    this._feMatG.setAttribute("type", "matrix");
    this._feMatG.setAttribute("values", "0 0 0 0 0  0 1 0 0 0  0 0 0 0 0  0 0 0 1 0");
    this._feMatG.setAttribute("result", "chanG");

    this._feDispB = document.createElementNS(SVG_NS, "feDisplacementMap");
    this._feDispB.setAttribute("in", "blurredSrc");
    this._feDispB.setAttribute("in2", "dispMap");
    this._feDispB.setAttribute("xChannelSelector", "R");
    this._feDispB.setAttribute("yChannelSelector", "G");
    this._feDispB.setAttribute("result", "dispB");

    this._feMatB = document.createElementNS(SVG_NS, "feColorMatrix");
    this._feMatB.setAttribute("in", "dispB");
    this._feMatB.setAttribute("type", "matrix");
    this._feMatB.setAttribute("values", "0 0 0 0 0  0 0 0 0 0  0 0 1 0 0  0 0 0 1 0");
    this._feMatB.setAttribute("result", "chanB");

    this._feBlendRG = document.createElementNS(SVG_NS, "feBlend");
    this._feBlendRG.setAttribute("in", "chanR");
    this._feBlendRG.setAttribute("in2", "chanG");
    this._feBlendRG.setAttribute("mode", "screen");
    this._feBlendRG.setAttribute("result", "chanRG");

    this._feBlendRGB = document.createElementNS(SVG_NS, "feBlend");
    this._feBlendRGB.setAttribute("in", "chanRG");
    this._feBlendRGB.setAttribute("in2", "chanB");
    this._feBlendRGB.setAttribute("mode", "screen");
    this._feBlendRGB.setAttribute("result", "finalOut");

    filter.append(
      this._feImage,
      this._feBlur,
      this._feDisp,
      this._feDispR,
      this._feMatR,
      this._feMatG,
      this._feDispB,
      this._feMatB,
      this._feBlendRG,
      this._feBlendRGB
    );
    this._svgRoot.appendChild(filter);
    this._filterEl = filter;
    this.update(this.config);
  }

  update(partialConfig = {}) {
    this.config = { ...this.config, ...partialConfig };
    const cfg = this.config;

    // 1. Generate or reuse cached displacement map
    const map = generateDisplacementMap({
      width: cfg.width,
      height: cfg.height,
      borderRadius: cfg.borderRadius,
      depth: cfg.depth,
      curvature: cfg.curvature,
      splay: cfg.splay,
    });
    this._lastMap = map;

    this._feImage.setAttribute("href", map.dataUrl);
    this._feImage.setAttribute("width", String(map.width));
    this._feImage.setAttribute("height", String(map.height));

    // 2. Blur & refraction scales
    this._feBlur.setAttribute("stdDeviation", String(Math.max(0, cfg.blur * 0.6)));
    const baseScale = Number(cfg.refractionScale);
    const ca = Number(cfg.chromaticAberration);

    this._feDisp.setAttribute("scale", String(baseScale));
    this._feDispR.setAttribute("scale", String(baseScale + ca * 2.2));
    this._feDispB.setAttribute("scale", String(Math.max(0, baseScale - ca * 2.2)));

    return map;
  }

  /**
   * Applies optical surface styles (tint, opacity, specular gradient,
   * edge highlight, glow, border-radius) to a DOM lens shell.
   */
  applyLensStyle(lensEl, refractionTargetEl = null) {
    const cfg = this.config;
    const { r, g, b } = hexToRgb(cfg.tint);
    const angle = Number(cfg.specularAngle);
    const edge = clamp(Number(cfg.edgeHighlight), 0, 1);
    const glow = clamp(Number(cfg.glow), 0, 1);
    const op = clamp(Number(cfg.opacity), 0, 0.75);

    lensEl.style.width = `${cfg.width}px`;
    lensEl.style.height = `${cfg.height}px`;
    lensEl.style.borderRadius = `${cfg.borderRadius}px`;
    lensEl.style.background = `
      linear-gradient(${angle}deg,
        rgba(255, 255, 255, ${(edge * 0.34).toFixed(3)}) 0%,
        rgba(${r}, ${g}, ${b}, ${op.toFixed(3)}) 28%,
        rgba(${r}, ${g}, ${b}, ${(op * 0.45).toFixed(3)}) 68%,
        rgba(255, 255, 255, ${(edge * 0.22).toFixed(3)}) 100%)
    `;
    lensEl.style.boxShadow = `
      inset 0 1px 0 rgba(255, 255, 255, ${(edge * 0.65).toFixed(3)}),
      inset 0 -1px 0 rgba(255, 255, 255, ${(edge * 0.22).toFixed(3)}),
      inset 1px 0 0 rgba(255, 255, 255, ${(edge * 0.28).toFixed(3)}),
      inset -1px 0 0 rgba(255, 255, 255, ${(edge * 0.16).toFixed(3)}),
      0 14px 36px rgba(0, 0, 0, 0.42),
      0 0 ${Math.round(glow * 42)}px rgba(${r}, ${g}, ${b}, ${(glow * 0.45).toFixed(3)})
    `;

    if (refractionTargetEl) {
      refractionTargetEl.style.filter = `url(#${this.filterId})`;
    }
  }

  getLastMap() {
    return this._lastMap;
  }

  destroy() {
    if (this._filterEl) {
      this._filterEl.remove();
      this._filterEl = null;
    }
  }
}
