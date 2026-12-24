(() => {
  "use strict";

  const WIDTH = 480;
  const HEIGHT = 360;
  const CROP_UNIT = 4096.0;
  const YSM1_MAGIC = 0x314d5359;

  const TEX_SOLID = 0;
  const TEX_FONT0 = 1;
  const TEX_FONT1 = 2;
  const TEX_FONT2 = 3;
  const TEX_MASK = 4;
  const TEX_SKIN = 5;
  const TEX_ART = 6;
  const TEX_COLLECTION_ART = 7;
  const TEX_THUMB = 8;
  const TEX_GLYPHS = 9;
  const TEX_VIDEO = 10;

  const canvas = document.getElementById("y2-canvas");
  const elConn = document.getElementById("conn-badge");
  const elFps = document.getElementById("fps-badge");
  const elScreenBadge = document.getElementById("screen-badge");
  const elPowerOverlay = document.getElementById("power-overlay");

  function hexFromU64(dv, offset) {
    const lo = dv.getUint32(offset, true);
    const hi = dv.getUint32(offset + 4, true);
    return hi.toString(16).padStart(8, "0") + lo.toString(16).padStart(8, "0");
  }

  function rgbaFromU32(c) {
    return [
      ((c >>> 24) & 0xff) / 255.0,
      ((c >>> 16) & 0xff) / 255.0,
      ((c >>> 8) & 0xff) / 255.0,
      (c & 0xff) / 255.0,
    ];
  }

  function cssFromU32(c) {
    const r = (c >>> 24) & 0xff;
    const g = (c >>> 16) & 0xff;
    const b = (c >>> 8) & 0xff;
    const a = (c & 0xff) / 255.0;
    return `rgba(${r}, ${g}, ${b}, ${a.toFixed(3)})`;
  }

  function formatDuration(ms) {
    const totalSec = Math.max(0, Math.floor((ms || 0) / 1000));
    const hrs = Math.floor(totalSec / 3600);
    const mins = Math.floor((totalSec % 3600) / 60);
    const secs = totalSec % 60;
    if (hrs > 0) {
      return `${hrs}:${String(mins).padStart(2, "0")}:${String(secs).padStart(2, "0")}`;
    }
    return `${mins}:${String(secs).padStart(2, "0")}`;
  }

  function expandA8ToRgba(a8) {
    const out = new Uint8Array(a8.length * 4);
    for (let i = 0; i < a8.length; i++) {
      const j = i * 4;
      out[j] = 255;
      out[j + 1] = 255;
      out[j + 2] = 255;
      out[j + 3] = a8[i];
    }
    return out;
  }

  function parseFrame(buf) {
    if (buf.byteLength < 48) return null;
    const dv = new DataView(buf);
    if (dv.getUint32(0, true) !== YSM1_MAGIC) return null;
    const frameSeq = dv.getUint32(4, true);
    const stateRev = dv.getUint32(8, true);
    const skinRev = dv.getUint32(12, true);
    const glyphWrites = dv.getUint32(16, true);
    const quadCount = dv.getUint32(20, true);
    const artKey = hexFromU64(dv, 24);
    const collKey = hexFromU64(dv, 32);
    const flags = dv.getUint32(40, true);
    const videoRev = dv.getUint32(44, true);

    const quads = new Array(quadCount);
    let pos = 48;
    for (let i = 0; i < quadCount; i++) {
      if (pos + 40 > buf.byteLength) break;
      const tex = dv.getUint8(pos);
      const hasWarp = dv.getUint8(pos + 1);
      const color = dv.getUint32(pos + 4, true);
      const x = dv.getFloat32(pos + 8, true);
      const y = dv.getFloat32(pos + 12, true);
      const w = dv.getFloat32(pos + 16, true);
      const h = dv.getFloat32(pos + 20, true);
      const sx = dv.getUint16(pos + 24, true);
      const sy = dv.getUint16(pos + 26, true);
      const sw = dv.getUint16(pos + 28, true);
      const sh = dv.getUint16(pos + 30, true);
      const key = hexFromU64(dv, pos + 32);
      pos += 40;
      let warp = null;
      if (hasWarp && pos + 48 <= buf.byteLength) {
        const corners = [
          [dv.getFloat32(pos, true), dv.getFloat32(pos + 4, true)],
          [dv.getFloat32(pos + 8, true), dv.getFloat32(pos + 12, true)],
          [dv.getFloat32(pos + 16, true), dv.getFloat32(pos + 20, true)],
          [dv.getFloat32(pos + 24, true), dv.getFloat32(pos + 28, true)],
        ];
        const colors = [
          dv.getUint32(pos + 32, true),
          dv.getUint32(pos + 36, true),
          dv.getUint32(pos + 40, true),
          dv.getUint32(pos + 44, true),
        ];
        warp = { corners, colors };
        pos += 48;
      }
      quads[i] = { tex, color, x, y, w, h, sx, sy, sw, sh, key, warp };
    }

    return {
      frameSeq,
      stateRev,
      skinRev,
      glyphWrites,
      artKey,
      collKey,
      hasArt: (flags & 1) !== 0,
      roundArt: (flags & 2) !== 0,
      roundColl: (flags & 4) !== 0,
      animating: (flags & 8) !== 0,
      screenOff: (flags & 16) !== 0,
      lightMode: (flags & 32) !== 0,
      hasVideo: (flags & 64) !== 0,
      videoRev,
      quads,
    };
  }

  // Heckbert projective weights for a convex quad matching graphics.c (`rb_graphics_quad_warp`).
  function heckbertQ(c) {
    const [p0, p1, p2, p3] = c;
    const ax = p2[0] - p0[0];
    const ay = p2[1] - p0[1];
    const bx = p3[0] - p1[0];
    const by = p3[1] - p1[1];
    const den = ax * by - ay * bx;
    if (Math.abs(den) < 1e-4) {
      return [1, 1, 1, 1];
    }
    const cx = p1[0] - p0[0];
    const cy = p1[1] - p0[1];
    const s = (cx * by - cy * bx) / den;
    if (s <= 0.01 || s >= 0.99) {
      return [1, 1, 1, 1];
    }
    const ix = p0[0] + s * ax;
    const iy = p0[1] + s * ay;
    const d0 = Math.hypot(ix - p0[0], iy - p0[1]);
    const d1 = Math.hypot(ix - p1[0], iy - p1[1]);
    const d2 = Math.hypot(ix - p2[0], iy - p2[1]);
    const d3 = Math.hypot(ix - p3[0], iy - p3[1]);
    if (d0 < 1e-3 || d1 < 1e-3 || d2 < 1e-3 || d3 < 1e-3) {
      return [1, 1, 1, 1];
    }
    return [(d0 + d2) / d2, (d1 + d3) / d3, (d0 + d2) / d0, (d1 + d3) / d1];
  }

  class TextureManager {
    constructor(onUpdate) {
      this.onUpdate = onUpdate;
      this.fonts = [null, null, null];
      this.mask = null;
      this.glyphs = null;
      this.glyphWritesLoaded = -1;
      this.glyphFetching = false;
      this.skin = null;
      this.skinRevLoaded = -1;
      this.skinFetching = false;
      this.video = null;
      this.videoRevLoaded = -1;
      this.videoRevWanted = -1;
      this.videoFetching = false;
      this.covers = new Map();
      this.coverInflight = new Set();
    }

    async loadStaticAtlases() {
      const fetchAtlas = async (url, isRgba = false) => {
        const res = await fetch(url);
        if (!res.ok) return null;
        const w = Number(res.headers.get("X-Width") || 0);
        const h = Number(res.headers.get("X-Height") || 0);
        const writes = Number(res.headers.get("X-Writes") || 0);
        const raw = new Uint8Array(await res.arrayBuffer());
        const expected = isRgba ? w * h * 4 : w * h;
        if (!w || !h || raw.byteLength !== expected) return null;
        const rgba = isRgba ? raw : expandA8ToRgba(raw);
        return { w, h, rgba, rawA8: isRgba ? null : raw, writes };
      };

      const [f0, f1, f2, mask, glyphs] = await Promise.all([
        fetchAtlas("/api/font/0.a8"),
        fetchAtlas("/api/font/1.a8"),
        fetchAtlas("/api/font/2.a8"),
        fetchAtlas("/api/masks.a8"),
        fetchAtlas("/api/glyphs.a8"),
      ]);
      this.fonts = [f0, f1, f2];
      this.mask = mask;
      if (glyphs) {
        this.glyphs = glyphs;
        this.glyphWritesLoaded = glyphs.writes;
      }
      this.onUpdate("static");
    }

    ensureGlyphs(writes) {
      if (writes === this.glyphWritesLoaded || this.glyphFetching) return;
      this.glyphFetching = true;
      fetch("/api/glyphs.a8")
        .then(async (res) => {
          if (!res.ok) return;
          const w = Number(res.headers.get("X-Width") || 0);
          const h = Number(res.headers.get("X-Height") || 0);
          const actualWrites = Number(res.headers.get("X-Writes") || writes);
          const raw = new Uint8Array(await res.arrayBuffer());
          if (w && h && raw.byteLength === w * h) {
            this.glyphs = { w, h, rgba: expandA8ToRgba(raw), rawA8: raw, writes: actualWrites };
            this.glyphWritesLoaded = actualWrites;
            this.onUpdate("glyphs");
          } else if (w === 0) {
            this.glyphWritesLoaded = actualWrites;
          }
        })
        .catch(() => {})
        .finally(() => {
          this.glyphFetching = false;
        });
    }

    ensureSkin(skinRev) {
      if (skinRev === this.skinRevLoaded || this.skinFetching) return;
      this.skinFetching = true;
      fetch("/api/skin/meta")
        .then(async (res) => {
          if (!res.ok) return;
          const meta = await res.json();
          if (!meta.active || !meta.atlas_width || !meta.atlas_height) {
            this.skin = null;
            this.skinRevLoaded = meta.rev;
            this.onUpdate("skin");
            return;
          }
          const atlasRes = await fetch("/api/skin/atlas.rgba");
          if (!atlasRes.ok) return;
          const w = Number(atlasRes.headers.get("X-Width") || meta.atlas_width);
          const h = Number(atlasRes.headers.get("X-Height") || meta.atlas_height);
          const rgba = new Uint8Array(await atlasRes.arrayBuffer());
          if (w > 0 && h > 0 && rgba.byteLength === w * h * 4) {
            this.skin = { w, h, rgba, rev: meta.rev };
            this.skinRevLoaded = meta.rev;
            this.onUpdate("skin");
          }
        })
        .catch(() => {})
        .finally(() => {
          this.skinFetching = false;
        });
    }

    ensureVideo(videoRev) {
      this.videoRevWanted = videoRev;
      if (videoRev === this.videoRevLoaded || this.videoFetching) return;
      this.videoFetching = true;
      let shouldRetry = false;
      fetch(`/api/video.rgba?rev=${encodeURIComponent(videoRev)}`)
        .then(async (res) => {
          if (!res.ok) return;
          const w = Number(res.headers.get("X-Width") || 0);
          const h = Number(res.headers.get("X-Height") || 0);
          const actualRev = Number(res.headers.get("X-Rev") || videoRev);
          const rgba = new Uint8Array(await res.arrayBuffer());
          if (w > 0 && h > 0 && rgba.byteLength === w * h * 4) {
            this.video = { w, h, rgba, rev: actualRev };
            this.videoRevLoaded = actualRev;
            this.onUpdate("video");
          } else {
            this.video = null;
            this.videoRevLoaded = actualRev;
            this.onUpdate("video");
          }
          shouldRetry = this.videoRevWanted !== this.videoRevLoaded;
        })
        .catch(() => {})
        .finally(() => {
          this.videoFetching = false;
          if (shouldRetry && this.videoRevWanted !== videoRev) {
            this.ensureVideo(this.videoRevWanted);
          }
        });
    }

    getCover(keyHex, size, rounded) {
      if (!keyHex || keyHex === "0000000000000000") return null;
      const id = `${keyHex}:${size}:${rounded ? 1 : 0}`;
      const hit = this.covers.get(id);
      if (hit) return hit;
      if (!this.coverInflight.has(id)) {
        this.coverInflight.add(id);
        fetch(`/api/cover?key=${keyHex}&size=${size}&rounded=${rounded ? 1 : 0}`)
          .then(async (res) => {
            if (!res.ok) return;
            const w = Number(res.headers.get("X-Width") || size);
            const h = Number(res.headers.get("X-Height") || size);
            const rgba = new Uint8Array(await res.arrayBuffer());
            if (rgba.byteLength === w * h * 4) {
              this.covers.set(id, { id, w, h, rgba });
              if (this.covers.size > 160) {
                const oldest = this.covers.keys().next().value;
                this.covers.delete(oldest);
              }
              this.onUpdate("cover");
            }
          })
          .catch(() => {})
          .finally(() => {
            this.coverInflight.delete(id);
          });
      }
      return null;
    }
  }

  class WebGLRenderer {
    constructor(canvasEl, textures) {
      this.textures = textures;
      this.gl =
        canvasEl.getContext("webgl2", { alpha: false, antialias: true, preserveDrawingBuffer: false }) ||
        canvasEl.getContext("webgl", { alpha: false, antialias: true, preserveDrawingBuffer: false });
      if (!this.gl) {
        throw new Error("WebGL unavailable");
      }
      this.isWebGL2 = typeof WebGL2RenderingContext !== "undefined" && this.gl instanceof WebGL2RenderingContext;
      this.gpuCache = new WeakMap();
      this.lastVideoEntry = null;
      this.lastVideoGpu = null;
      this.init();
    }

    init() {
      const gl = this.gl;
      const vsSrc = `
        attribute vec2 aPos;
        attribute vec3 aTex;
        attribute vec4 aColor;
        varying vec3 vTex;
        varying vec4 vColor;
        void main() {
          vec2 clip = vec2(aPos.x / 240.0 - 1.0, 1.0 - aPos.y / 180.0);
          gl_Position = vec4(clip, 0.0, 1.0);
          vTex = aTex;
          vColor = aColor;
        }
      `;
      const fsSrc = `
        precision mediump float;
        uniform sampler2D uTex;
        varying vec3 vTex;
        varying vec4 vColor;
        void main() {
          gl_FragColor = texture2DProj(uTex, vTex) * vColor;
        }
      `;
      const compile = (type, src) => {
        const s = gl.createShader(type);
        gl.shaderSource(s, src);
        gl.compileShader(s);
        if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) {
          throw new Error(gl.getShaderInfoLog(s) || "shader compile");
        }
        return s;
      };
      const prog = gl.createProgram();
      gl.attachShader(prog, compile(gl.VERTEX_SHADER, vsSrc));
      gl.attachShader(prog, compile(gl.FRAGMENT_SHADER, fsSrc));
      gl.linkProgram(prog);
      if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) {
        throw new Error(gl.getProgramInfoLog(prog) || "program link");
      }

      this.prog = prog;
      this.aPos = gl.getAttribLocation(prog, "aPos");
      this.aTex = gl.getAttribLocation(prog, "aTex");
      this.aColor = gl.getAttribLocation(prog, "aColor");
      this.uTex = gl.getUniformLocation(prog, "uTex");
      this.vbo = gl.createBuffer();
      this.solidTex = this.createTex(1, 1, new Uint8Array([255, 255, 255, 255]), false);
      this.buf = new Float32Array(9 * 6 * 256);

      gl.useProgram(prog);
      gl.bindBuffer(gl.ARRAY_BUFFER, this.vbo);
      gl.enableVertexAttribArray(this.aPos);
      gl.enableVertexAttribArray(this.aTex);
      gl.enableVertexAttribArray(this.aColor);
      gl.vertexAttribPointer(this.aPos, 2, gl.FLOAT, false, 36, 0);
      gl.vertexAttribPointer(this.aTex, 3, gl.FLOAT, false, 36, 8);
      gl.vertexAttribPointer(this.aColor, 4, gl.FLOAT, false, 36, 20);
      gl.uniform1i(this.uTex, 0);
      gl.pixelStorei(gl.UNPACK_PREMULTIPLY_ALPHA_WEBGL, false);
      gl.enable(gl.BLEND);
      gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);
    }

    createTex(w, h, rgba, mipmap) {
      const gl = this.gl;
      const tex = gl.createTexture();
      gl.bindTexture(gl.TEXTURE_2D, tex);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, w, h, 0, gl.RGBA, gl.UNSIGNED_BYTE, rgba);
      const isPow2 = (n) => n > 0 && (n & (n - 1)) === 0;
      if (mipmap && (this.isWebGL2 || (isPow2(w) && isPow2(h)))) {
        gl.generateMipmap(gl.TEXTURE_2D);
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR_MIPMAP_LINEAR);
      } else {
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
      }
      return { tex, w, h };
    }

    getGpuTex(entry, mipmap = false) {
      if (!entry) return null;
      let gpu = this.gpuCache.get(entry);
      if (!gpu) {
        gpu = this.createTex(entry.w, entry.h, entry.rgba, mipmap);
        this.gpuCache.set(entry, gpu);
      }
      return gpu;
    }

    resolveQuad(q, frame) {
      let gpu = null;
      let texW = 1;
      let texH = 1;
      let cropUnit = false;

      switch (q.tex) {
        case TEX_SOLID:
          gpu = this.solidTex;
          break;
        case TEX_FONT0:
          gpu = this.getGpuTex(this.textures.fonts[0]);
          break;
        case TEX_FONT1:
          gpu = this.getGpuTex(this.textures.fonts[1]);
          break;
        case TEX_FONT2:
          gpu = this.getGpuTex(this.textures.fonts[2]);
          break;
        case TEX_MASK:
          gpu = this.getGpuTex(this.textures.mask);
          break;
        case TEX_GLYPHS:
          gpu = this.getGpuTex(this.textures.glyphs);
          break;
        case TEX_SKIN:
          gpu = this.getGpuTex(this.textures.skin);
          break;
        case TEX_ART:
          gpu = this.getGpuTex(this.textures.getCover(frame.artKey, 180, frame.roundArt), true);
          cropUnit = true;
          break;
        case TEX_COLLECTION_ART:
          gpu = this.getGpuTex(this.textures.getCover(frame.collKey, 180, frame.roundColl), true);
          cropUnit = true;
          break;
        case TEX_THUMB:
          gpu = this.getGpuTex(this.textures.getCover(q.key, 128, frame.roundColl), true);
          cropUnit = true;
          break;
        case TEX_VIDEO:
          if (this.lastVideoEntry !== this.textures.video) {
            if (this.lastVideoGpu) {
              this.gl.deleteTexture(this.lastVideoGpu.tex);
            }
            this.lastVideoEntry = this.textures.video;
            this.lastVideoGpu = this.getGpuTex(this.textures.video, false);
          }
          gpu = this.lastVideoGpu;
          cropUnit = true;
          break;
        default:
          return null;
      }

      if (!gpu) return null;
      texW = gpu.w;
      texH = gpu.h;

      let u0 = 0;
      let v0 = 0;
      let u1 = 1;
      let v1 = 1;
      if (q.tex !== TEX_SOLID) {
        if (cropUnit) {
          if (q.sw > 0 || q.sh > 0) {
            u0 = q.sx / CROP_UNIT;
            v0 = q.sy / CROP_UNIT;
            u1 = (q.sx + q.sw) / CROP_UNIT;
            v1 = (q.sy + q.sh) / CROP_UNIT;
          }
        } else {
          if (q.sw === 0 || q.sh === 0) return null;
          u0 = q.sx / texW;
          v0 = q.sy / texH;
          u1 = (q.sx + q.sw) / texW;
          v1 = (q.sy + q.sh) / texH;
        }
      }
      return { tex: gpu.tex, u0, v0, u1, v1 };
    }

    render(frame) {
      const gl = this.gl;
      gl.viewport(0, 0, WIDTH, HEIGHT);
      gl.clearColor(6 / 255, 7 / 255, 10 / 255, 1);
      gl.clear(gl.COLOR_BUFFER_BIT);

      const neededFloats = frame.quads.length * 54;
      if (this.buf.length < neededFloats) {
        this.buf = new Float32Array(Math.max(neededFloats, this.buf.length * 2));
      }

      let activeTex = null;
      let vertCount = 0;

      const flush = () => {
        if (vertCount === 0 || !activeTex) return;
        gl.bindTexture(gl.TEXTURE_2D, activeTex);
        gl.bufferData(gl.ARRAY_BUFFER, this.buf.subarray(0, vertCount * 9), gl.STREAM_DRAW);
        gl.drawArrays(gl.TRIANGLES, 0, vertCount);
        vertCount = 0;
      };

      const pushV = (px, py, u, v, q, c) => {
        const i = vertCount * 9;
        this.buf[i] = px;
        this.buf[i + 1] = py;
        this.buf[i + 2] = u * q;
        this.buf[i + 3] = v * q;
        this.buf[i + 4] = q;
        this.buf[i + 5] = c[0];
        this.buf[i + 6] = c[1];
        this.buf[i + 7] = c[2];
        this.buf[i + 8] = c[3];
        vertCount++;
      };

      for (let i = 0; i < frame.quads.length; i++) {
        const quad = frame.quads[i];
        if (!quad) continue;
        if (!quad.warp) {
          if ((quad.color & 0xff) === 0 || quad.w <= 0 || quad.h <= 0) continue;
        } else {
          const cols = quad.warp.colors;
          if ((cols[0] & 0xff) === 0 && (cols[1] & 0xff) === 0 && (cols[2] & 0xff) === 0 && (cols[3] & 0xff) === 0) {
            continue;
          }
        }
        const resolved = this.resolveQuad(quad, frame);
        if (!resolved) continue;

        if (resolved.tex !== activeTex) {
          flush();
          activeTex = resolved.tex;
        }

        const { u0, v0, u1, v1 } = resolved;
        if (!quad.warp) {
          const c = rgbaFromU32(quad.color);
          const x0 = quad.x;
          const y0 = quad.y;
          const x1 = quad.x + quad.w;
          const y1 = quad.y + quad.h;
          pushV(x0, y0, u0, v0, 1, c);
          pushV(x1, y0, u1, v0, 1, c);
          pushV(x1, y1, u1, v1, 1, c);
          pushV(x0, y0, u0, v0, 1, c);
          pushV(x1, y1, u1, v1, 1, c);
          pushV(x0, y1, u0, v1, 1, c);
        } else {
          const c0 = rgbaFromU32(quad.warp.colors[0]);
          const c1 = rgbaFromU32(quad.warp.colors[1]);
          const c2 = rgbaFromU32(quad.warp.colors[2]);
          const c3 = rgbaFromU32(quad.warp.colors[3]);
          const p = quad.warp.corners;
          const q = heckbertQ(p);
          pushV(p[0][0], p[0][1], u0, v0, q[0], c0);
          pushV(p[1][0], p[1][1], u1, v0, q[1], c1);
          pushV(p[2][0], p[2][1], u1, v1, q[2], c2);
          pushV(p[0][0], p[0][1], u0, v0, q[0], c0);
          pushV(p[2][0], p[2][1], u1, v1, q[2], c2);
          pushV(p[3][0], p[3][1], u0, v1, q[3], c3);
        }
      }
      flush();
    }
  }

  // Fallback Canvas 2D renderer porting render_previews.py behavior when WebGL is unavailable.
  class Canvas2DRenderer {
    constructor(canvasEl, textures) {
      this.ctx = canvasEl.getContext("2d");
      this.textures = textures;
      this.atlasCache = new WeakMap();
      this.scratch = document.createElement("canvas");
      this.scratchCtx = this.scratch.getContext("2d");
    }

    getCanvas(entry) {
      if (!entry) return null;
      let c = this.atlasCache.get(entry);
      if (!c) {
        c = document.createElement("canvas");
        c.width = entry.w;
        c.height = entry.h;
        const x = c.getContext("2d");
        const img = new ImageData(new Uint8ClampedArray(entry.rgba), entry.w, entry.h);
        x.putImageData(img, 0, 0);
        this.atlasCache.set(entry, c);
      }
      return c;
    }

    render(frame) {
      const ctx = this.ctx;
      ctx.fillStyle = "rgb(6, 7, 10)";
      ctx.fillRect(0, 0, WIDTH, HEIGHT);

      for (const q of frame.quads) {
        if (!q) continue;
        if (q.tex === TEX_SOLID && !q.warp) {
          if ((q.color & 0xff) === 0 || q.w <= 0 || q.h <= 0) continue;
          ctx.fillStyle = cssFromU32(q.color);
          ctx.fillRect(q.x, q.y, q.w, q.h);
          continue;
        }
        if (q.warp) {
          const p = q.warp.corners;
          const cols = q.warp.colors;
          const maxA = Math.max(cols[0] & 0xff, cols[1] & 0xff, cols[2] & 0xff, cols[3] & 0xff);
          if (maxA === 0) continue;
          ctx.save();
          ctx.beginPath();
          ctx.moveTo(p[0][0], p[0][1]);
          ctx.lineTo(p[1][0], p[1][1]);
          ctx.lineTo(p[2][0], p[2][1]);
          ctx.lineTo(p[3][0], p[3][1]);
          ctx.closePath();
          ctx.clip();
          const xs = p.map((pt) => pt[0]);
          const ys = p.map((pt) => pt[1]);
          const minX = Math.min(...xs);
          const minY = Math.min(...ys);
          const maxX = Math.max(...xs);
          const maxY = Math.max(...ys);
          const g = ctx.createLinearGradient(0, minY, 0, maxY);
          g.addColorStop(0, cssFromU32(cols[0]));
          g.addColorStop(1, cssFromU32(cols[3]));
          ctx.fillStyle = g;
          ctx.fillRect(minX, minY, maxX - minX, maxY - minY);
          ctx.restore();
          continue;
        }
        let entry = null;
        let isMask = false;
        let cropUnit = false;
        if (q.tex === TEX_FONT0) { entry = this.textures.fonts[0]; isMask = true; }
        else if (q.tex === TEX_FONT1) { entry = this.textures.fonts[1]; isMask = true; }
        else if (q.tex === TEX_FONT2) { entry = this.textures.fonts[2]; isMask = true; }
        else if (q.tex === TEX_MASK) { entry = this.textures.mask; isMask = true; }
        else if (q.tex === TEX_GLYPHS) { entry = this.textures.glyphs; isMask = true; }
        else if (q.tex === TEX_SKIN) { entry = this.textures.skin; }
        else if (q.tex === TEX_ART) { entry = this.textures.getCover(frame.artKey, 180, frame.roundArt); cropUnit = true; }
        else if (q.tex === TEX_COLLECTION_ART) { entry = this.textures.getCover(frame.collKey, 180, frame.roundColl); cropUnit = true; }
        else if (q.tex === TEX_THUMB) { entry = this.textures.getCover(q.key, 128, frame.roundColl); cropUnit = true; }
        else if (q.tex === TEX_VIDEO) { entry = this.textures.video; cropUnit = true; }
        const srcCanvas = this.getCanvas(entry);
        if (!srcCanvas) continue;
        let sx = q.sx, sy = q.sy, sw = q.sw, sh = q.sh;
        if (cropUnit) {
          if (sw === 0 && sh === 0) { sx = 0; sy = 0; sw = entry.w; sh = entry.h; }
          else {
            sx = (sx / CROP_UNIT) * entry.w;
            sy = (sy / CROP_UNIT) * entry.h;
            sw = (sw / CROP_UNIT) * entry.w;
            sh = (sh / CROP_UNIT) * entry.h;
          }
        }
        if (sw <= 0 || sh <= 0) continue;
        if (isMask) {
          const rw = Math.max(1, Math.ceil(q.w));
          const rh = Math.max(1, Math.ceil(q.h));
          this.scratch.width = rw;
          this.scratch.height = rh;
          this.scratchCtx.clearRect(0, 0, rw, rh);
          this.scratchCtx.globalCompositeOperation = "source-over";
          this.scratchCtx.drawImage(srcCanvas, sx, sy, sw, sh, 0, 0, rw, rh);
          this.scratchCtx.globalCompositeOperation = "source-in";
          this.scratchCtx.fillStyle = cssFromU32(q.color);
          this.scratchCtx.fillRect(0, 0, rw, rh);
          ctx.drawImage(this.scratch, q.x, q.y, q.w, q.h);
        } else {
          ctx.save();
          ctx.globalAlpha = (q.color & 0xff) / 255.0;
          ctx.drawImage(srcCanvas, sx, sy, sw, sh, q.x, q.y, q.w, q.h);
          ctx.restore();
        }
      }
    }
  }

  // Runtime state & communication
  let latestFrame = null;
  let lastState = null;
  let lastStateRev = -1;
  let lastGiftsRev = -1;
  let lastGifts = null;
  let fetchingState = false;
  let fetchingGifts = false;
  let giftsEditorDirty = false;
  let giftsEditorDropId = null;
  let splashAnimFrame = null;
  let splashDragging = false;
  let ws = null;
  let reconnectTimer = null;
  let fpsCount = 0;
  let fpsLast = performance.now();
  let renderPending = false;
  let rendererMode = "WebGL";

  const textures = new TextureManager(() => scheduleRender());
  let renderer;
  try {
    renderer = new WebGLRenderer(canvas, textures);
    rendererMode = renderer.isWebGL2 ? "WebGL2" : "WebGL1";
  } catch (_) {
    renderer = new Canvas2DRenderer(canvas, textures);
    rendererMode = "Canvas2D";
  }
  elFps.textContent = `${rendererMode} · — fps`;

  function scheduleRender() {
    if (document.hidden || renderPending || !latestFrame) return;
    renderPending = true;
    requestAnimationFrame(() => {
      renderPending = false;
      if (!latestFrame) return;
      renderer.render(latestFrame);
      fpsCount++;
      const now = performance.now();
      if (now - fpsLast >= 1000) {
        const fps = Math.round((fpsCount * 1000) / (now - fpsLast));
        elFps.textContent = `${rendererMode} · ${fps} fps`;
        fpsCount = 0;
        fpsLast = now;
      }
    });
  }

  function handleBinaryFrame(buf) {
    const frame = parseFrame(buf);
    if (!frame) return;
    latestFrame = frame;
    textures.ensureGlyphs(frame.glyphWrites);
    textures.ensureSkin(frame.skinRev);
    if (frame.videoRev > 0) {
      textures.ensureVideo(frame.videoRev);
    }
    if (frame.stateRev !== lastStateRev) {
      fetchState();
    }
    elPowerOverlay.hidden = !frame.screenOff;
    scheduleRender();
  }

  async function fetchState() {
    if (fetchingState) return;
    fetchingState = true;
    try {
      const res = await fetch("/api/state");
      if (!res.ok) return;
      const state = await res.json();
      lastState = state;
      lastStateRev = state.state_rev;
      if (state.video_rev > 0) {
        textures.ensureVideo(state.video_rev);
      }
      applyStateToUi(state);
      if (state.gifts_rev !== lastGiftsRev) {
        fetchGifts();
      }
    } catch (_) {
    } finally {
      fetchingState = false;
    }
  }

  async function pollFrameOnce() {
    try {
      const res = await fetch("/api/frame");
      if (res.ok) {
        handleBinaryFrame(await res.arrayBuffer());
      }
    } catch (_) {}
  }

  function sendCommand(payload) {
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify(payload));
      return;
    }
    fetch("/api/command", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(payload),
    })
      .then(async (res) => {
        if (res.ok) {
          const state = await res.json();
          lastState = state;
          lastStateRev = state.state_rev;
          applyStateToUi(state);
          pollFrameOnce();
        }
      })
      .catch(() => {});
  }

  function connectWs() {
    if (reconnectTimer) {
      clearTimeout(reconnectTimer);
      reconnectTimer = null;
    }
    const proto = location.protocol === "https:" ? "wss:" : "ws:";
    const sock = new WebSocket(`${proto}//${location.host}/ws`);
    sock.binaryType = "arraybuffer";
    sock.onopen = () => {
      elConn.textContent = "Live WS";
      elConn.className = "pill pill-ok";
      fetchState();
    };
    sock.onmessage = (ev) => {
      if (ev.data instanceof ArrayBuffer) {
        handleBinaryFrame(ev.data);
      }
    };
    sock.onclose = () => {
      elConn.textContent = "Reconnecting…";
      elConn.className = "pill pill-warn";
      if (!reconnectTimer) {
        reconnectTimer = setTimeout(connectWs, 1000);
      }
    };
    sock.onerror = () => {
      elConn.textContent = "Offline";
      elConn.className = "pill pill-err";
    };
    ws = sock;
  }

  // Fallback polling when WS is down & page is visible
  setInterval(() => {
    if (document.hidden) return;
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      pollFrameOnce();
    } else if (lastState && lastState.queued_toasts > 0) {
      fetchState();
    }
  }, 500);

  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) {
      pollFrameOnce();
      fetchState();
      scheduleRender();
    }
  });

  // UI binding helpers
  const elToggleLight = document.getElementById("toggle-light");
  const elToggleMotion = document.getElementById("toggle-motion");
  const elSkinTitle = document.getElementById("active-skin-title");
  const elSkinSub = document.getElementById("active-skin-sub");
  const elInspectAssetsLink = document.getElementById("link-inspect-assets");
  const elSkinCount = document.getElementById("skin-count");
  const elSkinList = document.getElementById("skin-list");
  const elCustomSkin = document.getElementById("custom-skin-path");
  const elHrState = document.getElementById("hot-reload-state");
  const elHrDir = document.getElementById("hot-reload-dir");
  const elHrError = document.getElementById("hot-reload-error");
  const elHrWarn = document.getElementById("hot-reload-warnings");

  const elActiveNotice = document.getElementById("active-notice");
  const elDismissAlert = document.getElementById("btn-dismiss-alert");
  const elBatterySlider = document.getElementById("battery-slider");
  const elBatteryVal = document.getElementById("battery-val");
  const elCharging = document.getElementById("charging-select");
  const elLowBattery = document.getElementById("low-battery-select");
  const elToggleWifi = document.getElementById("toggle-wifi");
  const elToggleBt = document.getElementById("toggle-bt");

  const elNpTitle = document.getElementById("np-title");
  const elNpBadge = document.getElementById("np-badge");
  const elNpMeta = document.getElementById("np-meta");
  const elSeekSlider = document.getElementById("seek-slider");
  const elNpPos = document.getElementById("np-pos");
  const elNpDur = document.getElementById("np-dur");
  const elBtnPlayPause = document.getElementById("btn-playpause");
  const elBtnFav = document.getElementById("btn-fav");
  const elBtnShuffle = document.getElementById("btn-shuffle");
  const elBtnRepeat = document.getElementById("btn-repeat");
  const elVolSlider = document.getElementById("volume-slider");
  const elVolVal = document.getElementById("volume-val");

  let seekingDrag = false;
  let batteryDrag = false;
  let volDrag = false;

  function applyStateToUi(state) {
    elScreenBadge.textContent = state.filter
      ? `Screen: ${state.screen} (${state.filter})`
      : `Screen: ${state.screen}`;

    elToggleLight.checked = state.light_mode;
    elToggleMotion.checked = state.ui_motion;

    document.querySelectorAll("[data-album-view]").forEach((b) => {
      b.setAttribute("aria-pressed", String(b.dataset.albumView === state.playback.album_view));
    });

    // Skins & hot-reload info
    const activeEntry = state.skins.find((s) => s.id === state.active_theme);
    if (state.light_mode) {
      elSkinTitle.textContent = "Reborn Light";
      elSkinSub.textContent = "Built-in light theme";
    } else if (!state.active_theme) {
      elSkinTitle.textContent = "Reborn Dark";
      elSkinSub.textContent = "Built-in dark theme";
    } else if (activeEntry) {
      elSkinTitle.textContent = activeEntry.name;
      elSkinSub.textContent = [activeEntry.author, activeEntry.version].filter(Boolean).join(" · ") || activeEntry.id;
    } else {
      elSkinTitle.textContent = state.active_theme;
      elSkinSub.textContent = "Custom skin";
    }

    const hr = state.hot_reload;
    if (hr.watching) {
      const ts = hr.last_reload_unix_ms
        ? ` · ${new Date(hr.last_reload_unix_ms).toLocaleTimeString()}`
        : "";
      elHrState.textContent = `Watching (${hr.reload_count} reloads${ts})`;
      elHrState.className = hr.last_error ? "pill pill-err" : "pill pill-ok";
      elHrDir.textContent = hr.watch_dir || "";
    } else {
      elHrState.textContent = "Built-in (no folder watch)";
      elHrState.className = "pill";
      elHrDir.textContent = "Select any skin folder to auto-watch edits every 250ms.";
    }
    if (hr.last_error) {
      elHrError.hidden = false;
      elHrError.textContent = `Load error: ${hr.last_error}`;
    } else {
      elHrError.hidden = true;
    }
    if (hr.warnings && hr.warnings.length > 0) {
      elHrWarn.hidden = false;
      elHrWarn.textContent = `Warnings (${hr.warnings.length}): ${hr.warnings.slice(0, 3).join(" | ")}`;
    } else {
      elHrWarn.hidden = true;
    }

    if (state.gifts_rev !== lastGiftsRev && !fetchingGifts) {
      fetchGifts();
    }
    if (elInspectAssetsLink) {
      elInspectAssetsLink.href =
        !state.light_mode && state.active_theme
          ? `/assets?skin=${encodeURIComponent(state.active_theme)}`
          : "/assets";
    }
    renderSkinList(state);

    // Notifications & Status bar
    elActiveNotice.textContent = state.notice
      ? `${state.notice}${state.queued_toasts ? ` (+${state.queued_toasts} queued)` : ""}`
      : state.queued_toasts
        ? `(queued: ${state.queued_toasts})`
        : "(none)";
    elDismissAlert.hidden = !state.has_alert;

    if (!batteryDrag) {
      elBatterySlider.value = String(state.status.battery_percent);
      elBatteryVal.textContent = `${state.status.battery_percent}%`;
    }
    elCharging.value = state.status.charging;
    elToggleWifi.checked = state.status.wifi_powered && state.status.wifi_connected;
    elToggleBt.checked = state.status.bt_powered && state.status.bt_connected;
    document.querySelectorAll("[data-usb]").forEach((b) => {
      b.setAttribute("aria-pressed", String(b.dataset.usb === state.status.usb));
    });

    // Playback
    const pb = state.playback;
    elNpTitle.textContent = pb.title || "Nothing Playing";
    const srKhz = pb.sample_rate ? `${(pb.sample_rate / 1000).toFixed(pb.sample_rate % 1000 ? 1 : 0)} kHz` : "";
    elNpBadge.textContent = [pb.codec.toUpperCase(), srKhz].filter(Boolean).join(" · ") || pb.state;
    elNpMeta.textContent = `${pb.artist || "—"} — ${pb.album || "—"} (${pb.queue_index + 1}/${pb.queue_len})`;
    elBtnPlayPause.textContent = pb.state === "playing" ? "Pause" : "Play";
    elBtnFav.setAttribute("aria-pressed", String(pb.favorite));
    elBtnFav.textContent = pb.favorite ? "♥ Favorited" : "♡ Fav";
    elBtnShuffle.textContent = `Shuffle: ${cap(pb.shuffle)}`;
    elBtnRepeat.textContent = `Repeat: ${cap(pb.repeat)}`;
    elNpPos.textContent = formatDuration(pb.position_ms);
    elNpDur.textContent = formatDuration(pb.duration_ms);
    if (!seekingDrag) {
      const frac = pb.duration_ms > 0 ? Math.round((pb.position_ms / pb.duration_ms) * 1000) : 0;
      elSeekSlider.value = String(Math.max(0, Math.min(1000, frac)));
    }
    if (!volDrag) {
      elVolSlider.value = String(pb.volume);
      elVolVal.textContent = `${pb.volume}%`;
    }
  }

  function cap(s) {
    return s ? s.charAt(0).toUpperCase() + s.slice(1) : "";
  }

  function renderSkinList(state) {
    const builtIn = [
      { id: "", name: "Reborn Dark", description: "Built-in default look", swatch: [0x090c12ff, 0x161b24ff, 0xf2f4f8ff, 0x4da3ffff], problem: null },
      { id: "reborn-light", name: "Reborn Light", description: "Built-in light look", swatch: [0xf4f5f7ff, 0xffffffff, 0x14161aff, 0x2563ebff], problem: null },
    ];
    const items = [...builtIn, ...state.skins];
    elSkinCount.textContent = `${state.skins.length} shipped/custom + 2 built-in`;
    const signature = items.map((s) => `${s.id}:${s.problem || ""}:${s.id === state.active_theme}`).join("|");
    if (elSkinList.dataset.sig === signature) return;
    elSkinList.dataset.sig = signature;
    elSkinList.innerHTML = "";

    for (const s of items) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "skin-item";
      const selected = state.light_mode ? s.id === "reborn-light" : s.id === state.active_theme;
      btn.setAttribute("aria-pressed", String(selected));
      if (s.problem) {
        btn.title = `Manifest error: ${s.problem}`;
      } else {
        btn.title = s.dir || s.description || s.name;
      }

      const head = document.createElement("div");
      head.className = "skin-item-head";
      const nameSpan = document.createElement("span");
      nameSpan.className = "skin-name";
      nameSpan.textContent = s.name;

      const swWrap = document.createElement("span");
      swWrap.className = "swatches";
      for (const c of s.swatch || []) {
        const sw = document.createElement("span");
        sw.className = "swatch";
        sw.style.background = cssFromU32(c);
        swWrap.appendChild(sw);
      }
      head.append(nameSpan, swWrap);

      const meta = document.createElement("span");
      meta.className = "skin-meta";
      meta.textContent = s.problem
        ? `Error: ${s.problem}`
        : s.is_custom
          ? "Custom watched folder"
          : s.author || s.description || s.id || "Built-in";

      btn.append(head, meta);
      btn.addEventListener("click", () => {
        sendCommand({ cmd: "set_theme", id: s.id });
      });
      elSkinList.appendChild(btn);
    }
  }

  // Smooth local seekbar interpolation when playing
  setInterval(() => {
    if (document.hidden || !lastState || seekingDrag) return;
    const pb = lastState.playback;
    if (pb.state === "playing" && pb.duration_ms > 0) {
      pb.position_ms = Math.min(pb.duration_ms, pb.position_ms + 250);
      elNpPos.textContent = formatDuration(pb.position_ms);
      elSeekSlider.value = String(Math.round((pb.position_ms / pb.duration_ms) * 1000));
    }
  }, 250);

  // Workbench tabs & appearance toggle
  const tabButtons = Array.from(document.querySelectorAll("[data-tab]"));
  const tabPanels = Array.from(document.querySelectorAll("[data-panel]"));

  function activateTab(target, focusTab = false) {
    for (const t of tabButtons) {
      const selected = t.dataset.tab === target;
      t.setAttribute("aria-selected", String(selected));
      t.tabIndex = selected ? 0 : -1;
      if (selected) {
        t.scrollIntoView({ block: "nearest", inline: "nearest" });
        if (focusTab) t.focus();
      }
    }
    for (const p of tabPanels) {
      if (p.dataset.panel === target) {
        p.hidden = false;
      } else {
        p.hidden = "until-found";
      }
    }
    if (target === "unlocks") {
      fetchGifts();
    }
  }

  tabButtons.forEach((tab, idx) => {
    tab.tabIndex = tab.getAttribute("aria-selected") === "true" ? 0 : -1;
    tab.addEventListener("click", () => activateTab(tab.dataset.tab, false));
    tab.addEventListener("keydown", (e) => {
      if (e.key === "ArrowRight" || e.key === "ArrowLeft" || e.key === "Home" || e.key === "End") {
        e.preventDefault();
        let next = idx;
        if (e.key === "ArrowRight") next = (idx + 1) % tabButtons.length;
        else if (e.key === "ArrowLeft") next = (idx - 1 + tabButtons.length) % tabButtons.length;
        else if (e.key === "Home") next = 0;
        else if (e.key === "End") next = tabButtons.length - 1;
        activateTab(tabButtons[next].dataset.tab, true);
      }
    });
  });

  tabPanels.forEach((panel) => {
    panel.addEventListener("beforematch", () => activateTab(panel.dataset.panel, false));
  });

  function applyStudioTheme(mode) {
    if (mode === "auto" || !mode) {
      document.documentElement.removeAttribute("data-studio-theme");
      mode = "auto";
    } else {
      document.documentElement.setAttribute("data-studio-theme", mode);
    }
    document.querySelectorAll("[data-studio-theme]").forEach((b) => {
      b.setAttribute("aria-pressed", String(b.dataset.studioTheme === mode));
    });
  }

  try {
    applyStudioTheme(localStorage.getItem("alexsim.studioTheme") || "auto");
  } catch (_) {
    applyStudioTheme("auto");
  }

  document.querySelectorAll("[data-studio-theme]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const mode = btn.dataset.studioTheme;
      applyStudioTheme(mode);
      try {
        localStorage.setItem("alexsim.studioTheme", mode);
      } catch (_) {}
    });
  });

  // Physical buttons (click & hold)
  document.querySelectorAll("[data-control]").forEach((btn) => {
    const control = btn.dataset.control;
    let activePointerId = null;

    const down = (e) => {
      if (e.button !== undefined && e.button !== 0) return;
      e.preventDefault();
      activePointerId = e.pointerId;
      btn.setPointerCapture?.(e.pointerId);
      btn.classList.add("is-pressed");
      sendCommand({ cmd: "input_down", control });
    };
    const up = (e) => {
      if (activePointerId !== e.pointerId) return;
      activePointerId = null;
      btn.classList.remove("is-pressed");
      sendCommand({ cmd: "input_up", control });
    };
    btn.addEventListener("pointerdown", down);
    btn.addEventListener("pointerup", up);
    btn.addEventListener("pointercancel", up);
  });

  // Click-wheel rotary drag & mouse-wheel scrolling
  const clickWheel = document.getElementById("click-wheel");
  const wheelIndicator = document.getElementById("wheel-indicator");
  let wheelAngleDeg = 0;
  let draggingWheel = false;
  let dragLastRad = 0;
  let dragAccumRad = 0;
  const STEP_RAD = 0.36;

  function emitWheel(delta) {
    if (!delta) return;
    wheelAngleDeg = (wheelAngleDeg + delta * 18) % 360;
    wheelIndicator.style.transform = `rotate(${wheelAngleDeg}deg)`;
    sendCommand({ cmd: "wheel", delta });
  }

  clickWheel.addEventListener("pointerdown", (e) => {
    if (e.target !== clickWheel) return;
    const rect = clickWheel.getBoundingClientRect();
    const cx = rect.left + rect.width / 2;
    const cy = rect.top + rect.height / 2;
    draggingWheel = true;
    dragLastRad = Math.atan2(e.clientY - cy, e.clientX - cx);
    dragAccumRad = 0;
    clickWheel.setPointerCapture?.(e.pointerId);
  });

  clickWheel.addEventListener("pointermove", (e) => {
    if (!draggingWheel) return;
    const rect = clickWheel.getBoundingClientRect();
    const cx = rect.left + rect.width / 2;
    const cy = rect.top + rect.height / 2;
    const rad = Math.atan2(e.clientY - cy, e.clientX - cx);
    let diff = rad - dragLastRad;
    if (diff > Math.PI) diff -= Math.PI * 2;
    if (diff < -Math.PI) diff += Math.PI * 2;
    dragLastRad = rad;
    dragAccumRad += diff;
    while (Math.abs(dragAccumRad) >= STEP_RAD) {
      const step = dragAccumRad > 0 ? 1 : -1;
      dragAccumRad -= step * STEP_RAD;
      emitWheel(step);
    }
  });

  const endWheelDrag = () => {
    draggingWheel = false;
  };
  clickWheel.addEventListener("pointerup", endWheelDrag);
  clickWheel.addEventListener("pointercancel", endWheelDrag);

  let wheelAccumY = 0;
  const onMouseWheel = (e) => {
    e.preventDefault();
    wheelAccumY += Math.abs(e.deltaY) >= Math.abs(e.deltaX) ? e.deltaY : e.deltaX;
    const threshold = 24;
    while (Math.abs(wheelAccumY) >= threshold) {
      const dir = wheelAccumY > 0 ? 1 : -1;
      wheelAccumY -= dir * threshold;
      emitWheel(dir);
    }
  };
  clickWheel.addEventListener("wheel", onMouseWheel, { passive: false });
  canvas.addEventListener("wheel", onMouseWheel, { passive: false });

  // Quick wheel & hold buttons
  document.getElementById("btn-wheel-ccw").addEventListener("click", () => emitWheel(-1));
  document.getElementById("btn-wheel-cw").addEventListener("click", () => emitWheel(1));
  document.getElementById("btn-hold-select").addEventListener("click", () =>
    sendCommand({ cmd: "input_hold", control: "select" })
  );
  document.getElementById("btn-hold-menu").addEventListener("click", () =>
    sendCommand({ cmd: "input_hold", control: "back" })
  );

  // Keyboard controls (guarded while editing inputs/selects)
  const heldKeys = new Set();
  const keyControlMap = {
    Enter: "select",
    " ": "select",
    Escape: "back",
    Backspace: "back",
    m: "back",
    M: "back",
    ArrowLeft: "previous",
    "[": "previous",
    ArrowRight: "next",
    "]": "next",
    p: "play_pause",
    P: "play_pause",
    o: "power",
    O: "power",
    "=": "volume_up",
    "+": "volume_up",
    "-": "volume_down",
  };

  window.addEventListener("keydown", (e) => {
    const tag = document.activeElement?.tagName;
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") {
      if (document.activeElement.type !== "range" && document.activeElement.type !== "checkbox") {
        return;
      }
    }
    if (e.key === "ArrowUp" || e.key === "k" || e.key === "K") {
      e.preventDefault();
      emitWheel(-1);
      return;
    }
    if (e.key === "ArrowDown" || e.key === "j" || e.key === "J") {
      e.preventDefault();
      emitWheel(1);
      return;
    }
    const control = keyControlMap[e.key];
    if (!control) return;
    e.preventDefault();
    if (e.repeat || heldKeys.has(e.key)) return;
    heldKeys.add(e.key);
    sendCommand({ cmd: "input_down", control });
  });

  window.addEventListener("keyup", (e) => {
    if (!heldKeys.has(e.key)) return;
    heldKeys.delete(e.key);
    const control = keyControlMap[e.key];
    if (control) {
      sendCommand({ cmd: "input_up", control });
    }
  });

  // Panel controls
  elToggleLight.addEventListener("change", () => {
    sendCommand({ cmd: "set_light_mode", enabled: elToggleLight.checked });
  });
  elToggleMotion.addEventListener("change", () => {
    sendCommand({ cmd: "set_ui_motion", enabled: elToggleMotion.checked });
  });
  document.getElementById("btn-force-reload").addEventListener("click", () => {
    sendCommand({ cmd: "reload_skin" });
  });
  document.getElementById("btn-load-custom").addEventListener("click", () => {
    const path = elCustomSkin.value.trim();
    if (path) sendCommand({ cmd: "load_custom_skin", path });
  });
  elCustomSkin.addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      const path = elCustomSkin.value.trim();
      if (path) sendCommand({ cmd: "load_custom_skin", path });
    }
  });

  document.querySelectorAll("[data-album-view]").forEach((btn) => {
    btn.addEventListener("click", () => {
      sendCommand({ cmd: "set_album_view", view: btn.dataset.albumView });
    });
  });

  // Notifications & status bar listeners
  const elToastInput = document.getElementById("toast-input");
  document.getElementById("btn-send-toast").addEventListener("click", () => {
    sendCommand({ cmd: "toast", message: elToastInput.value || "Test Notification" });
  });
  elToastInput.addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      sendCommand({ cmd: "toast", message: elToastInput.value || "Test Notification" });
    }
  });
  document.querySelectorAll("[data-burst]").forEach((btn) => {
    btn.addEventListener("click", () => {
      sendCommand({ cmd: "toast_burst", kind: btn.dataset.burst, custom: elToastInput.value || null });
    });
  });
  document.getElementById("btn-clear-toast").addEventListener("click", () => {
    sendCommand({ cmd: "clear_toast" });
  });
  elDismissAlert.addEventListener("click", () => {
    sendCommand({ cmd: "dismiss_alert" });
  });

  function sendBattery() {
    sendCommand({
      cmd: "set_battery",
      percent: Number(elBatterySlider.value),
      charging: elCharging.value,
      low_battery: elLowBattery.value === "auto" ? null : elLowBattery.value,
    });
  }
  elBatterySlider.addEventListener("pointerdown", () => { batteryDrag = true; });
  elBatterySlider.addEventListener("input", () => {
    elBatteryVal.textContent = `${elBatterySlider.value}%`;
    sendBattery();
  });
  elBatterySlider.addEventListener("change", () => {
    batteryDrag = false;
    sendBattery();
  });
  elCharging.addEventListener("change", sendBattery);
  elLowBattery.addEventListener("change", sendBattery);

  elToggleWifi.addEventListener("change", () => {
    sendCommand({ cmd: "set_wifi", powered: elToggleWifi.checked, connected: elToggleWifi.checked });
  });
  elToggleBt.addEventListener("change", () => {
    sendCommand({ cmd: "set_bluetooth", powered: elToggleBt.checked, connected: elToggleBt.checked });
  });
  document.querySelectorAll("[data-usb]").forEach((btn) => {
    btn.addEventListener("click", () => {
      sendCommand({ cmd: "set_usb", state: btn.dataset.usb });
    });
  });

  // Playback listeners
  document.getElementById("btn-prev").addEventListener("click", () => sendCommand({ cmd: "prev_track" }));
  elBtnPlayPause.addEventListener("click", () => sendCommand({ cmd: "play_pause" }));
  document.getElementById("btn-next").addEventListener("click", () => sendCommand({ cmd: "next_track" }));
  elBtnFav.addEventListener("click", () => sendCommand({ cmd: "toggle_favorite" }));
  elBtnShuffle.addEventListener("click", () => sendCommand({ cmd: "cycle_shuffle" }));
  elBtnRepeat.addEventListener("click", () => sendCommand({ cmd: "cycle_repeat" }));

  elSeekSlider.addEventListener("pointerdown", () => { seekingDrag = true; });
  elSeekSlider.addEventListener("input", () => {
    if (lastState?.playback?.duration_ms) {
      elNpPos.textContent = formatDuration((Number(elSeekSlider.value) / 1000) * lastState.playback.duration_ms);
    }
  });
  elSeekSlider.addEventListener("change", () => {
    seekingDrag = false;
    sendCommand({ cmd: "seek_fraction", fraction: Number(elSeekSlider.value) / 1000 });
  });

  elVolSlider.addEventListener("pointerdown", () => { volDrag = true; });
  elVolSlider.addEventListener("input", () => {
    elVolVal.textContent = `${elVolSlider.value}%`;
    sendCommand({ cmd: "set_volume", volume: Number(elVolSlider.value) });
  });
  elVolSlider.addEventListener("change", () => {
    volDrag = false;
    sendCommand({ cmd: "set_volume", volume: Number(elVolSlider.value) });
  });

  document.querySelectorAll("[data-screen]").forEach((btn) => {
    btn.addEventListener("click", () => {
      sendCommand({ cmd: "set_screen", screen: btn.dataset.screen });
    });
  });

  // Unlocks & Drops Workbench
  const elGiftsModeSub = document.getElementById("gifts-mode-sub");
  const elGsTotal = document.getElementById("gs-total");
  const elGsLocked = document.getElementById("gs-locked");
  const elGsUnlocked = document.getElementById("gs-unlocked");
  const elGsUnseen = document.getElementById("gs-unseen");
  const elGsErrors = document.getElementById("gs-errors");
  const elGsWarnings = document.getElementById("gs-warnings");
  const elGiftsTimeGatePill = document.getElementById("gifts-time-gate-pill");
  const elGiftsClockInput = document.getElementById("gifts-clock-input");
  const elGiftsTzSelect = document.getElementById("gifts-tz-select");
  const elGiftsTimeValid = document.getElementById("gifts-time-valid");
  const elGiftsMilestone = document.getElementById("gifts-milestone-input");
  const elGiftsMilestoneList = document.getElementById("gifts-milestone-list");
  const elGiftsPresets = document.getElementById("gifts-presets");
  const elGiftsPosix = document.getElementById("gifts-posix-label");
  const elGiftsWatchPill = document.getElementById("gifts-watch-pill");
  const elGiftsWorkspace = document.getElementById("gifts-workspace-path");
  const elGiftsPathsMeta = document.getElementById("gifts-paths-meta");
  const elGiftsParseErrors = document.getElementById("gifts-parse-errors");
  const elGiftsDropList = document.getElementById("gifts-drop-list");
  const elGiftsInspector = document.getElementById("gifts-inspector");
  const elGiAccentDot = document.getElementById("gi-accent-dot");
  const elGiTitle = document.getElementById("gi-title");
  const elGiMeta = document.getElementById("gi-meta");
  const elGiStatusPill = document.getElementById("gi-status-pill");
  const elGiErrors = document.getElementById("gi-errors");
  const elGiWarnings = document.getElementById("gi-warnings");
  const elGiBannerImg = document.getElementById("gi-banner-img");
  const elGiBannerEmpty = document.getElementById("gi-banner-empty");
  const elGiBannerMeta = document.getElementById("gi-banner-meta");
  const elGiSkinName = document.getElementById("gi-skin-name");
  const elGiSkinSwatches = document.getElementById("gi-skin-swatches");
  const elGiSkinMeta = document.getElementById("gi-skin-meta");
  const elGiButtonsMeta = document.getElementById("gi-buttons-meta");
  const elGiTracksBody = document.getElementById("gi-tracks-body");
  const elGiM3u8Wrap = document.getElementById("gi-m3u8-wrap");
  const elGiM3u8Preview = document.getElementById("gi-m3u8-preview");
  const elGiJsonEditor = document.getElementById("gi-json-editor");
  const elGiJsonDirty = document.getElementById("gi-json-dirty");
  const elBtnGiMarkSeen = document.getElementById("btn-gi-mark-seen");
  const elBtnGiRelock = document.getElementById("btn-gi-relock");
  const elBtnGiOpenPlaylist = document.getElementById("btn-gi-open-playlist");
  const elBtnGiApplySkin = document.getElementById("btn-gi-apply-skin");
  const elSplashStatus = document.getElementById("splash-status");
  const elSplashPath = document.getElementById("splash-path-input");
  const elSplashProgress = document.getElementById("splash-progress");
  const elSplashProgressVal = document.getElementById("splash-progress-val");
  const elSplashError = document.getElementById("splash-error");

  function fmtBytes(n) {
    if (!n) return "—";
    if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
    if (n >= 1024) return `${Math.round(n / 1024)} KB`;
    return `${n} B`;
  }

  function selectedDrop() {
    if (!lastGifts || !lastGifts.drops.length) return null;
    return (
      lastGifts.drops.find((d) => d.drop_id === lastGifts.selected_drop_id) ||
      lastGifts.drops[0]
    );
  }

  async function fetchGifts() {
    if (fetchingGifts) return;
    fetchingGifts = true;
    try {
      const res = await fetch("/api/gifts");
      if (!res.ok) return;
      const data = await res.json();
      lastGifts = data;
      lastGiftsRev = data.rev;
      applyGiftsToUi(data);
    } catch (_) {
    } finally {
      fetchingGifts = false;
    }
  }

  function applyGiftsToUi(g) {
    elGiftsModeSub.textContent =
      g.mode === "workspace"
        ? "Workspace mode · Simulates unlocks in memory without moving vault files"
        : "Demo mode · Zero spoilers leaked to player while locked";

    const s = g.summary;
    elGsTotal.textContent = `${s.total} Drop${s.total === 1 ? "" : "s"}`;
    elGsLocked.textContent = `${s.locked} Locked`;
    elGsUnlocked.textContent = `${s.unlocked} Unlocked`;
    elGsUnseen.textContent = `${s.unseen} Unseen`;
    elGsErrors.textContent = `${s.errors} Error${s.errors === 1 ? "" : "s"}`;
    elGsErrors.className = s.errors > 0 ? "pill pill-err" : "pill";
    elGsWarnings.textContent = `${s.warnings} Warn`;
    elGsWarnings.className = s.warnings > 0 ? "pill pill-warn" : "pill";

    elGiftsTimeGatePill.textContent = g.effective_time_valid ? "Gate Open (Valid)" : "Gate Refused";
    elGiftsTimeGatePill.className = g.effective_time_valid ? "pill pill-ok" : "pill pill-err";
    elGiftsTimeGatePill.title = g.time_gate_reason;

    if (document.activeElement !== elGiftsClockInput) {
      elGiftsClockInput.value = g.clock_datetime;
    }
    if (document.activeElement !== elGiftsTzSelect) {
      if (!Array.from(elGiftsTzSelect.options).some((o) => o.value === g.timezone)) {
        const opt = document.createElement("option");
        opt.value = g.timezone;
        opt.textContent = g.timezone;
        elGiftsTzSelect.appendChild(opt);
      }
      elGiftsTzSelect.value = g.timezone;
    }
    elGiftsTimeValid.checked = g.time_valid;
    if (document.activeElement !== elGiftsMilestone) {
      elGiftsMilestone.value = g.milestone || "";
    }
    elGiftsMilestoneList.innerHTML = "";
    for (const ms of g.available_milestones || []) {
      const opt = document.createElement("option");
      opt.value = ms;
      elGiftsMilestoneList.appendChild(opt);
    }
    elGiftsPosix.textContent = `${g.posix_tz} · ${g.time_gate_reason}`;

    // Clock presets
    const presetSig = (g.presets || []).map((p) => `${p.id}:${p.datetime}`).join("|");
    if (elGiftsPresets.dataset.sig !== presetSig) {
      elGiftsPresets.dataset.sig = presetSig;
      elGiftsPresets.innerHTML = "";
      for (const p of g.presets || []) {
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "btn-chip";
        btn.textContent = p.label;
        btn.title = `${p.datetime} — ${p.description}`;
        btn.addEventListener("click", () => {
          sendCommand({ cmd: "gifts_set_clock", datetime: p.datetime });
        });
        elGiftsPresets.appendChild(btn);
      }
    }

    // Workspace watch info
    if (g.mode === "workspace") {
      elGiftsWatchPill.textContent = `Watching (${g.reload_count} reloads)`;
      elGiftsWatchPill.className = g.last_error || g.parse_errors.length ? "pill pill-warn" : "pill pill-ok";
      elGiftsPathsMeta.textContent = `gifts: ${g.gifts_dir || "—"} | sd: ${g.sd_dir || "—"} | skins: ${g.skins_dest_dir || "—"}`;
      if (document.activeElement !== elGiftsWorkspace && g.workspace_path && !elGiftsWorkspace.value) {
        elGiftsWorkspace.value = g.workspace_path;
      }
    } else {
      elGiftsWatchPill.textContent = "Demo Drops";
      elGiftsWatchPill.className = "pill";
      elGiftsPathsMeta.textContent = "Point at any authoring folder with drops/, banners/, vault_skins/, and sd/.gift_vault/.";
    }
    if (g.parse_errors && g.parse_errors.length) {
      elGiftsParseErrors.hidden = false;
      elGiftsParseErrors.textContent = `Manifest errors: ${g.parse_errors.join(" | ")}`;
    } else if (g.last_error) {
      elGiftsParseErrors.hidden = false;
      elGiftsParseErrors.textContent = g.last_error;
    } else {
      elGiftsParseErrors.hidden = true;
    }

    // Drop cards
    elGiftsDropList.innerHTML = "";
    for (const d of g.drops || []) {
      const card = document.createElement("button");
      card.type = "button";
      card.className = "drop-card";
      card.style.setProperty("--drop-accent", d.accent_hex || "#ff5ea8");
      card.setAttribute("aria-pressed", String(d.drop_id === g.selected_drop_id));

      const head = document.createElement("div");
      head.className = "drop-card-head";
      const title = document.createElement("span");
      title.className = "drop-card-title";
      title.textContent = d.title;
      const stPill = document.createElement("span");
      if (d.status === "unlocked_unseen") {
        stPill.className = "mini-pill mini-pill-new";
        stPill.textContent = "NEW";
      } else if (d.status === "unlocked_seen") {
        stPill.className = "mini-pill mini-pill-ok";
        stPill.textContent = "SEEN";
      } else {
        stPill.className = "mini-pill";
        stPill.textContent = d.due_now ? "DUE" : "LOCKED";
      }
      head.append(title, stPill);

      const meta = document.createElement("span");
      meta.className = "drop-card-meta mono";
      meta.textContent = `${d.drop_id} · ${d.kind} · rev ${d.revision}`;

      const when = document.createElement("span");
      when.className = "drop-card-meta";
      when.textContent = d.unlock_at
        ? `Unlock: ${d.unlock_at}${d.milestone ? ` or ${d.milestone}` : ""}`
        : d.milestone
          ? `Milestone: ${d.milestone}`
          : "No trigger set";

      const tags = document.createElement("div");
      tags.className = "drop-card-tags";
      if (d.tracks.length) {
        const t = document.createElement("span");
        t.className = "mini-pill";
        t.textContent = `${d.tracks.length} track${d.tracks.length === 1 ? "" : "s"}`;
        tags.appendChild(t);
      }
      if (d.skin.skin_id) {
        const sk = document.createElement("span");
        sk.className = "mini-pill";
        sk.textContent = `skin: ${d.skin.skin_id}`;
        tags.appendChild(sk);
      }
      if (d.errors.length) {
        const er = document.createElement("span");
        er.className = "mini-pill mini-pill-err";
        er.textContent = `${d.errors.length} err`;
        tags.appendChild(er);
      }
      if (d.warnings.length) {
        const wn = document.createElement("span");
        wn.className = "mini-pill mini-pill-warn";
        wn.textContent = `${d.warnings.length} warn`;
        tags.appendChild(wn);
      }

      card.append(head, meta, when, tags);
      card.addEventListener("click", () => {
        giftsEditorDirty = false;
        sendCommand({ cmd: "gifts_select_drop", drop_id: d.drop_id });
      });
      elGiftsDropList.appendChild(card);
    }

    // Selected Drop Inspector
    const cur = selectedDrop();
    if (!cur) {
      elGiftsInspector.hidden = true;
    } else {
      elGiftsInspector.hidden = false;
      elGiAccentDot.style.background = cur.accent_hex || "#ff5ea8";
      elGiTitle.textContent = cur.title;
      elGiMeta.textContent = `${cur.drop_id} · ${cur.kind} · rev ${cur.revision} · reason: ${cur.eval_reason}${cur.target_local_label ? ` (${cur.target_local_label})` : ""}`;
      if (cur.status === "unlocked_unseen") {
        elGiStatusPill.className = "pill pill-accent";
        elGiStatusPill.textContent = "UNLOCKED · NEW";
      } else if (cur.status === "unlocked_seen") {
        elGiStatusPill.className = "pill pill-ok";
        elGiStatusPill.textContent = `UNLOCKED · SEEN (${cur.unlocked_label || "ok"})`;
      } else {
        elGiStatusPill.className = cur.due_now ? "pill pill-warn" : "pill";
        elGiStatusPill.textContent = cur.due_now ? "LOCKED (DUE NOW)" : "LOCKED";
      }

      elBtnGiMarkSeen.disabled = cur.status !== "unlocked_unseen";
      elBtnGiRelock.disabled = cur.status === "locked";
      elBtnGiOpenPlaylist.disabled = !cur.playlist_abs_path;
      elBtnGiApplySkin.disabled = !cur.skin.skin_id || !cur.skin.exists;

      if (cur.errors.length) {
        elGiErrors.hidden = false;
        elGiErrors.textContent = `Errors: ${cur.errors.join(" | ")}`;
      } else {
        elGiErrors.hidden = true;
      }
      if (cur.warnings.length) {
        elGiWarnings.hidden = false;
        elGiWarnings.textContent = `Warnings: ${cur.warnings.join(" | ")}`;
      } else {
        elGiWarnings.hidden = true;
      }

      // Banner preview
      if (cur.banner.exists && cur.banner.valid) {
        elGiBannerImg.hidden = false;
        elGiBannerEmpty.hidden = true;
        const nextSrc = `/api/gifts/banner?drop_id=${encodeURIComponent(cur.drop_id)}&rev=${g.rev}`;
        if (elGiBannerImg.dataset.src !== nextSrc) {
          elGiBannerImg.dataset.src = nextSrc;
          elGiBannerImg.src = nextSrc;
        }
        elGiBannerMeta.textContent = `${cur.banner.source} · ${cur.banner.width}×${cur.banner.height} · ${cur.banner.bytes ? fmtBytes(cur.banner.bytes) : "in-memory"}`;
      } else {
        elGiBannerImg.hidden = true;
        elGiBannerEmpty.hidden = false;
        elGiBannerEmpty.textContent = cur.banner.error || "Procedural Vice-night backdrop";
        elGiBannerMeta.textContent = cur.banner.path_configured || "(no banner_path)";
      }

      // Skin material
      elGiSkinName.textContent = cur.skin.skin_id
        ? `${cur.skin.skin_name || cur.skin.skin_id} (${cur.skin.source})`
        : "None";
      elGiSkinSwatches.innerHTML = "";
      for (const c of cur.skin.swatch || []) {
        const sw = document.createElement("span");
        sw.className = "swatch";
        sw.style.background = cssFromU32(c);
        elGiSkinSwatches.appendChild(sw);
      }
      elGiSkinMeta.textContent = cur.skin.skin_id
        ? cur.skin.problem
          ? `Problem: ${cur.skin.problem}`
          : `Valid · ${cur.skin.layouts.length} layout(s) · ${cur.skin.dir}`
        : "No skin attached to this drop.";
      elGiButtonsMeta.textContent = `Reveal buttons: ${cur.reveal_buttons.join(" · ")}`;

      // Track materials table
      elGiTracksBody.innerHTML = "";
      if (!cur.tracks.length) {
        const tr = document.createElement("tr");
        const td = document.createElement("td");
        td.colSpan = 5;
        td.className = "muted-sm";
        td.textContent = "No tracks attached to this drop.";
        tr.appendChild(td);
        elGiTracksBody.appendChild(tr);
      } else {
        for (const t of cur.tracks) {
          const tr = document.createElement("tr");
          const cIdx = document.createElement("td");
          cIdx.className = "mono";
          cIdx.textContent = String(t.index + 1);

          const cGate = document.createElement("td");
          const gp = document.createElement("span");
          gp.className = t.hide_until_unlock ? "mini-pill mini-pill-warn" : "mini-pill";
          gp.textContent = t.hide_until_unlock ? "VAULT" : "OPEN";
          cGate.appendChild(gp);

          const cTitle = document.createElement("td");
          cTitle.textContent = [t.title || "Untitled", t.artist].filter(Boolean).join(" — ");

          const cPath = document.createElement("td");
          cPath.className = "mono";
          cPath.textContent = t.hide_until_unlock
            ? `${t.vault_file} → ${t.resolved_relpath}`
            : t.resolved_relpath;

          const cStatus = document.createElement("td");
          const sp = document.createElement("span");
          if (t.error) {
            sp.className = "mini-pill mini-pill-err";
            sp.textContent = "MISSING";
            sp.title = t.error;
          } else if (t.shared_with && t.shared_with.length) {
            sp.className = "mini-pill mini-pill-warn";
            sp.textContent = `SHARED (${t.earliest_drop_id || "?"})`;
          } else {
            sp.className = "mini-pill mini-pill-ok";
            sp.textContent = t.file_size ? fmtBytes(t.file_size) : "OK";
          }
          cStatus.appendChild(sp);

          tr.append(cIdx, cGate, cTitle, cPath, cStatus);
          elGiTracksBody.appendChild(tr);
        }
      }

      // M3U8 preview
      if (cur.m3u8_preview) {
        elGiM3u8Wrap.hidden = false;
        elGiM3u8Preview.textContent = cur.m3u8_preview;
      } else {
        elGiM3u8Wrap.hidden = true;
      }

      // Raw JSON editor (only refresh when not actively dirty for this drop)
      if (!giftsEditorDirty || giftsEditorDropId !== cur.drop_id) {
        giftsEditorDropId = cur.drop_id;
        giftsEditorDirty = false;
        elGiJsonEditor.value = cur.raw_json;
        elGiJsonDirty.hidden = true;
      }
    }

    // Boot splash preview state
    const bs = g.boot_splash;
    elSplashStatus.textContent = bs.active
      ? `${bs.source === "demo" ? "Demo" : "PNG"} (${bs.width}×${bs.height})`
      : "Off";
    elSplashStatus.className = bs.active ? "pill pill-ok" : "pill";
    const pct = Math.round((bs.progress || 0) * 100);
    if (!splashAnimFrame && !splashDragging) {
      elSplashProgress.value = String(pct);
      elSplashProgressVal.textContent = `${pct}%`;
    }
    if (bs.error) {
      elSplashError.hidden = false;
      elSplashError.textContent = bs.error;
    } else {
      elSplashError.hidden = true;
    }
  }

  function pushClockFromInputs() {
    sendCommand({
      cmd: "gifts_set_clock",
      datetime: elGiftsClockInput.value || null,
      timezone: elGiftsTzSelect.value,
      time_valid: elGiftsTimeValid.checked,
    });
  }
  elGiftsClockInput.addEventListener("change", pushClockFromInputs);
  elGiftsTzSelect.addEventListener("change", pushClockFromInputs);
  elGiftsTimeValid.addEventListener("change", pushClockFromInputs);
  elGiftsMilestone.addEventListener("change", () => {
    sendCommand({ cmd: "gifts_set_milestone", milestone: elGiftsMilestone.value });
  });
  document.getElementById("btn-gifts-eval").addEventListener("click", () => {
    sendCommand({ cmd: "gifts_evaluate", auto_reveal: false });
  });
  document.getElementById("btn-gifts-eval-reveal").addEventListener("click", () => {
    sendCommand({ cmd: "gifts_evaluate", auto_reveal: true });
  });
  document.getElementById("btn-gifts-home").addEventListener("click", () => {
    sendCommand({ cmd: "gifts_preview_home" });
  });
  document.getElementById("btn-gifts-menu").addEventListener("click", () => {
    sendCommand({ cmd: "set_screen", screen: "unlocked" });
  });
  document.getElementById("btn-gifts-reset").addEventListener("click", () => {
    sendCommand({ cmd: "gifts_reset_states" });
  });

  document.getElementById("btn-gifts-load").addEventListener("click", () => {
    const path = elGiftsWorkspace.value.trim();
    if (path) sendCommand({ cmd: "gifts_load_workspace", path });
  });
  elGiftsWorkspace.addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      const path = elGiftsWorkspace.value.trim();
      if (path) sendCommand({ cmd: "gifts_load_workspace", path });
    }
  });
  document.getElementById("btn-gifts-demo").addEventListener("click", () => {
    giftsEditorDirty = false;
    sendCommand({ cmd: "gifts_use_demo" });
  });
  document.getElementById("btn-gifts-rescan").addEventListener("click", () => {
    sendCommand({ cmd: "gifts_rescan" });
  });

  document.getElementById("btn-create-drop").addEventListener("click", () => {
    const dropId = document.getElementById("new-drop-id").value.trim();
    const kind = document.getElementById("new-drop-kind").value;
    const title = document.getElementById("new-drop-title").value.trim();
    const unlockAt = document.getElementById("new-drop-unlock").value;
    if (!dropId || !title) return;
    giftsEditorDirty = false;
    sendCommand({ cmd: "gifts_create_drop", drop_id: dropId, kind, title, unlock_at: unlockAt });
    document.getElementById("new-drop-details").open = false;
  });

  document.getElementById("btn-gi-preview-new").addEventListener("click", () => {
    const cur = selectedDrop();
    if (cur) sendCommand({ cmd: "gifts_preview_reveal", drop_id: cur.drop_id, as_unseen: true, auto_chain: true });
  });
  document.getElementById("btn-gi-preview-seen").addEventListener("click", () => {
    const cur = selectedDrop();
    if (cur) sendCommand({ cmd: "gifts_preview_reveal", drop_id: cur.drop_id, as_unseen: false, auto_chain: false });
  });
  document.getElementById("btn-gi-unlock-new").addEventListener("click", () => {
    const cur = selectedDrop();
    if (cur) sendCommand({ cmd: "gifts_force_unlock", drop_id: cur.drop_id, seen: false });
  });
  elBtnGiMarkSeen.addEventListener("click", () => {
    const cur = selectedDrop();
    if (cur) sendCommand({ cmd: "gifts_mark_seen", drop_id: cur.drop_id });
  });
  elBtnGiRelock.addEventListener("click", () => {
    const cur = selectedDrop();
    if (cur) sendCommand({ cmd: "gifts_relock", drop_id: cur.drop_id });
  });
  elBtnGiOpenPlaylist.addEventListener("click", () => {
    const cur = selectedDrop();
    if (cur) sendCommand({ cmd: "gifts_open_playlist", drop_id: cur.drop_id });
  });
  elBtnGiApplySkin.addEventListener("click", () => {
    const cur = selectedDrop();
    if (cur?.skin?.skin_id) sendCommand({ cmd: "gifts_apply_skin", skin_id: cur.skin.skin_id });
  });

  elGiJsonEditor.addEventListener("input", () => {
    giftsEditorDirty = true;
    elGiJsonDirty.hidden = false;
  });
  document.getElementById("btn-gi-revert-json").addEventListener("click", () => {
    const cur = selectedDrop();
    if (cur) {
      elGiJsonEditor.value = cur.raw_json;
      giftsEditorDirty = false;
      elGiJsonDirty.hidden = true;
    }
  });
  document.getElementById("btn-gi-save-json").addEventListener("click", () => {
    const cur = selectedDrop();
    if (!cur) return;
    giftsEditorDirty = false;
    elGiJsonDirty.hidden = true;
    sendCommand({ cmd: "gifts_save_manifest", drop_id: cur.drop_id, json: elGiJsonEditor.value });
  });

  function stopSplashAnim() {
    if (splashAnimFrame !== null) {
      cancelAnimationFrame(splashAnimFrame);
      splashAnimFrame = null;
    }
  }
  function setSplashSliderUi(p) {
    const pct = Math.round(Math.max(0, Math.min(1, p)) * 100);
    elSplashProgress.value = String(pct);
    elSplashProgressVal.textContent = `${pct}%`;
  }
  function loadSplashFromInput() {
    stopSplashAnim();
    let path = elSplashPath.value.trim();
    if ((path.startsWith("\"") && path.endsWith("\"")) || (path.startsWith("'") && path.endsWith("'"))) {
      path = path.slice(1, -1).trim();
    }
    if (!path) return;
    setSplashSliderUi(0);
    sendCommand({ cmd: "gifts_set_boot_splash", path, progress: 0 });
  }
  document.getElementById("btn-splash-load").addEventListener("click", loadSplashFromInput);
  elSplashPath.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter") {
      ev.preventDefault();
      loadSplashFromInput();
    }
  });
  document.getElementById("btn-splash-demo").addEventListener("click", () => {
    stopSplashAnim();
    setSplashSliderUi(0);
    sendCommand({ cmd: "gifts_set_boot_splash", demo: true, progress: 0 });
  });
  document.getElementById("btn-splash-clear").addEventListener("click", () => {
    stopSplashAnim();
    sendCommand({ cmd: "gifts_set_boot_splash", clear: true });
  });
  elSplashProgress.addEventListener("pointerdown", () => {
    splashDragging = true;
  });
  window.addEventListener("pointerup", () => {
    splashDragging = false;
  });
  elSplashProgress.addEventListener("input", () => {
    stopSplashAnim();
    const pct = Number(elSplashProgress.value);
    elSplashProgressVal.textContent = `${pct}%`;
    sendCommand({ cmd: "gifts_set_boot_splash", progress: pct / 100 });
  });
  document.getElementById("btn-splash-play").addEventListener("click", () => {
    stopSplashAnim();
    const bs = lastGifts?.boot_splash;
    const ensureSplash = bs?.active ? {} : { demo: true };
    setSplashSliderUi(0);
    sendCommand({ cmd: "gifts_set_boot_splash", ...ensureSplash, progress: 0 });
    const startMs = performance.now();
    const durationMs = 500;
    const step = (now) => {
      const p = Math.min(1, Math.max(0, (now - startMs) / durationMs));
      setSplashSliderUi(p);
      sendCommand({ cmd: "gifts_set_boot_splash", progress: p });
      if (p >= 1) {
        splashAnimFrame = null;
        return;
      }
      splashAnimFrame = requestAnimationFrame(step);
    };
    splashAnimFrame = requestAnimationFrame(step);
  });

  // Boot sequence
  (async () => {
    await textures.loadStaticAtlases();
    await Promise.all([fetchState(), fetchGifts(), pollFrameOnce()]);
    connectWs();
  })();
})();
