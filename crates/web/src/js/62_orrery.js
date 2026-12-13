
  /* ---- orrery sky: persistent 3D cosmos, procedural celestial bodies, camera choreography ---- */
  //
  // Every agent in the crew is a procedural 3D celestial body (star, ringed planet, banded giant,
  // or cratered world) with 3D moons, tool satellite, speaking ripples, and dreaming motes.
  // Across `field`, `intimate`, and `circle` views, the 3D universe stays alive: the camera flies
  // from planet to planet in `intimate` mode and plunges into a 3D council conjunction in `circle`
  // mode while projecting HTML anchors for labels and keyboard navigation.

  let orrery = null;
  let orreryWaking = false;
  let orreryLoader = null;

  function orreryView() {
    return orrery;
  }

  function orreryNowMs() {
    return typeof performance !== "undefined" && typeof performance.now === "function"
      ? performance.now()
      : Date.now();
  }

  function nextOrreryFrame() {
    if (typeof requestAnimationFrame === "function") {
      return new Promise((resolve) => requestAnimationFrame(() => resolve()));
    }
    return Promise.resolve();
  }

  /**
   * Eclipse & Horizon shader preloading veil controller.
   *
   * Anti-flash policy:
   * - If all shaders finish compiling within `GRACE_MS` (warm GPU disk cache), skip revealing the
   *   bar UI and dissolve straight into the live 3D cosmos (`fast-exit`).
   * - Once revealed (`data-stage="visible"`), dwell at least `MIN_VISIBLE_MS` before pulsing to
   *   100% (`complete` for `COMPLETE_PULSE_MS`) and opening (`exiting`).
   * - Hard `SAFETY_TIMEOUT_MS` guard fails closed with an error if GPU shader compilation stalls.
   */
  function createOrreryLoaderController(rootEl, clockFn) {
    const nowMs = typeof clockFn === "function" ? clockFn : orreryNowMs;
    const noop = {
      update() {},
      finish() {},
      fail() {},
      isFinished: () => true,
      isStageVisible: () => false,
    };
    if (!rootEl) return noop;

    const GRACE_MS = 280;
    const MIN_VISIBLE_MS = 400;
    const COMPLETE_PULSE_MS = 140;
    const EXIT_MS = 540;
    const FAST_EXIT_MS = 240;
    const SAFETY_TIMEOUT_MS = 45000;

    const barEl = $("[data-orrery-loader-bar]", rootEl);
    const labelEl = $("[data-orrery-loader-label]", rootEl);
    const pctEl = $("[data-orrery-loader-pct]", rootEl);
    const timers = [];
    let progress = 0;
    let stageVisible = false;
    let stageShownAt = 0;
    let finished = false;
    let finishing = false;

    const schedule = (fn, ms) => {
      if (typeof setTimeout !== "function") {
        fn();
        return null;
      }
      const id = setTimeout(fn, ms);
      timers.push(id);
      return id;
    };

    const clearTimers = () => {
      if (typeof clearTimeout !== "function") return;
      while (timers.length > 0) {
        clearTimeout(timers.pop());
      }
    };

    const applyProgress = (pct, label) => {
      const clamped = Math.max(progress, Math.min(100, Number(pct) || 0));
      progress = clamped;
      rootEl.style.setProperty("--progress", (clamped / 100).toFixed(4));
      if (clamped > 0.5) rootEl.setAttribute("data-active", "true");
      const rounded = Math.round(clamped);
      if (barEl) barEl.setAttribute("aria-valuenow", String(rounded));
      if (pctEl) pctEl.textContent = `${rounded}%`;
      if (label && labelEl) labelEl.textContent = label;
    };

    const revealStage = () => {
      if (finishing || finished || stageVisible) return;
      stageVisible = true;
      stageShownAt = nowMs();
      rootEl.setAttribute("data-stage", "visible");
    };

    const removeNode = () => {
      finished = true;
      clearTimers();
      if (typeof rootEl.remove === "function") rootEl.remove();
    };

    const graceId = schedule(revealStage, GRACE_MS);
    const safetyId = schedule(() => fail("WebGL2 shader compilation timed out."), SAFETY_TIMEOUT_MS);

    function update(pct, label) {
      if (finishing || finished) return;
      applyProgress(pct, label);
    }

    function finish(immediate) {
      if (finishing || finished) return;
      finishing = true;
      if (typeof clearTimeout === "function") {
        if (graceId !== null) clearTimeout(graceId);
        if (safetyId !== null) clearTimeout(safetyId);
      }
      if (immediate || !stageVisible) {
        rootEl.setAttribute("data-state", "fast-exit");
        if (immediate) {
          removeNode();
          return;
        }
        schedule(removeNode, FAST_EXIT_MS);
        return;
      }

      applyProgress(100, "Observatory ready");
      const dwell = Math.max(0, MIN_VISIBLE_MS - (nowMs() - stageShownAt));
      const beginExit = () => {
        rootEl.setAttribute("data-state", "complete");
        schedule(() => {
          rootEl.setAttribute("data-state", "exiting");
          schedule(removeNode, EXIT_MS);
        }, COMPLETE_PULSE_MS);
      };
      if (dwell > 0) {
        schedule(beginExit, dwell);
      } else {
        beginExit();
      }
    }

    function fail(message) {
      if (finished) return;
      finishing = true;
      if (typeof clearTimeout === "function") {
        if (graceId !== null) clearTimeout(graceId);
        if (safetyId !== null) clearTimeout(safetyId);
      }
      clearTimers();
      stageVisible = true;
      rootEl.setAttribute("data-stage", "visible");
      rootEl.setAttribute("data-state", "unsupported");
      rootEl.setAttribute("role", "alert");
      if (labelEl) labelEl.textContent = message || "WebGL2 is required to run KrewOS.";
    }

    return {
      update,
      finish,
      fail,
      isFinished: () => finished || finishing,
      isStageVisible: () => stageVisible,
    };
  }

  function ensureOrreryLoader() {
    if (orreryLoader && !orreryLoader.isFinished()) return orreryLoader;
    const el = $("[data-orrery-loader]");
    orreryLoader = createOrreryLoaderController(el);
    return orreryLoader;
  }

  function failOrreryLoader(message) {
    const text = message || "WebGL2 is required to run KrewOS.";
    if (orreryLoader && !orreryLoader.isFinished()) {
      orreryLoader.fail(text);
      return;
    }
    const existing = $("[data-orrery-loader]");
    if (existing) {
      orreryLoader = createOrreryLoaderController(existing);
      orreryLoader.fail(text);
      return;
    }
    if (!document.body || typeof document.createElement !== "function") return;
    const veil = document.createElement("div");
    veil.className = "orrery-loader";
    veil.setAttribute("data-orrery-loader", "");
    veil.setAttribute("data-stage", "visible");
    veil.setAttribute("data-state", "unsupported");
    veil.setAttribute("role", "alert");
    const stage = document.createElement("div");
    stage.className = "orrery-loader__stage";
    const err = document.createElement("p");
    err.className = "orrery-loader__error";
    err.textContent = text;
    stage.append(err);
    veil.append(stage);
    document.body.append(veil);
  }

  const WEBGL2_CONTEXT_ATTRS = {
    antialias: false,
    stencil: false,
    alpha: true,
    depth: true,
    premultipliedAlpha: true,
    preserveDrawingBuffer: false,
    powerPreference: "high-performance",
    failIfMajorPerformanceCaveat: false,
  };

  function acquireWebGL2Context(canvas) {
    if (!canvas || typeof canvas.getContext !== "function") return null;
    try {
      return canvas.getContext("webgl2", WEBGL2_CONTEXT_ATTRS) || null;
    } catch (_) {
      return null;
    }
  }

  /**
   * Load the vendored Three.js module once, pre-compile all 13 GLSL shader programs asynchronously
   * while driving the Eclipse & Horizon loading bar, warm the first WebGL2 frame, and reveal the UI.
   * KrewOS requires WebGL2 (no 2D fallback): missing WebGL2 or initialization failure fails closed.
   */
  async function wakeOrrery() {
    if (orrery || orreryWaking) return;
    const field = $("[data-field]");
    const path = field ? field.getAttribute("data-three-module") : "";
    const loader = ensureOrreryLoader();
    if (!path) {
      failOrreryLoader("WebGL2 is required to run KrewOS.");
      return;
    }
    orreryWaking = true;
    try {
      loader.update(10, "Loading renderer…");
      const threeImport = import(path);
      const canvas = document.createElement("canvas");
      const gl = acquireWebGL2Context(canvas);
      if (!gl) {
        threeImport.catch(() => {});
        failOrreryLoader("WebGL2 is required to run KrewOS.");
        return;
      }
      const THREE = await threeImport;
      loader.update(18, "Loading renderer…");
      const built = buildOrrery(THREE, field, canvas, gl);
      if (typeof built.warmShaders === "function") {
        await built.warmShaders((pct, label) => loader.update(pct, label));
      }
      if (loader.isStageVisible && loader.isStageVisible()) {
        loader.update(97, "Calibrating atmosphere…");
        await nextOrreryFrame();
      }
      orrery = built;
      if (typeof syncActiveGenesisPreview === "function") syncActiveGenesisPreview();
      const now = orreryNowMs();
      orrery.paint(now, orbitSeconds);
      placeOrbits(orbitSeconds, orrery);
      followOrbit();
      await nextOrreryFrame();
      loader.finish(false);
    } catch (_) {
      orrery = null;
      $(".orrery", field)?.remove();
      failOrreryLoader("WebGL2 renderer failed to initialize.");
    } finally {
      orreryWaking = false;
    }
  }

  /**
   * Deterministic FNV-1a + SplitMix64 (matching `crates/web/src/sigil.rs`) so every agent's 3D
   * celestial body geometry (corona spikes, ring tilt, cloud bands, craters, moons, motes) is
   * identical on server and client, and morphs at 60fps during Genesis.
   */
  const MASK_64 = 0xffffffffffffffffn;

  function fnv1a64(text) {
    let hash = 0xcbf29ce484222325n;
    const prime = 0x100000001b3n;
    const raw = String(text || "");
    for (let i = 0; i < raw.length; i += 1) {
      hash ^= BigInt(raw.charCodeAt(i) & 0xff);
      hash = (hash * prime) & MASK_64;
    }
    return hash;
  }

  function splitMix64(seedBig) {
    let state = seedBig & MASK_64;
    const nextU64 = () => {
      state = (state + 0x9e3779b97f4a7c15n) & MASK_64;
      let z = state;
      z = ((z ^ (z >> 30n)) * 0xbf58476d1ce4e5b9n) & MASK_64;
      z = ((z ^ (z >> 27n)) * 0x94d049bb133111ebn) & MASK_64;
      return (z ^ (z >> 31n)) & MASK_64;
    };
    const unit = () => Number(nextU64() >> 11n) / 9007199254740992;
    const signed = () => unit() * 2 - 1;
    const below = (n) => Number(nextU64() % BigInt(n));
    const between = (low, high) => low + (high - low) * unit();
    return { nextU64, unit, signed, below, between };
  }

  /**
   * Map a server presence string to a numeric shader state `0..7` by character codes alone,
   * so the script never spells presence state literals.
   * 0=idle('i'), 1=queued('q'), 2=thinking('th'), 3=speaking('s'), 4=tool('to'), 5=dreaming('d'), 6=error('e'), 7=awaiting_approval('a')
   */
  function stateCodeOf(raw) {
    if (!raw || typeof raw !== "string") return 0;
    const c0 = raw.charCodeAt(0);
    const c1 = raw.charCodeAt(1) || 0;
    if (c0 === 113) return 1;
    if (c0 === 116) return c1 === 111 ? 4 : 2;
    if (c0 === 115) return 3;
    if (c0 === 100) return 5;
    if (c0 === 101) return 6;
    if (c0 === 97) return 7;
    return 0;
  }

  function sigilShape3D(seed, rank, rigorUnit) {
    const hash = fnv1a64(seed || "genesis");
    const rng = splitMix64(hash);
    const allKinds = [0, 1, 2, 3];
    const planetKinds = [1, 2, 3];
    const seeded = allKinds[rng.below(4)];
    const isSun = rank === "sun";
    const bodyType = isSun
      ? 0
      : seeded === 0
        ? planetKinds[Number((hash >> 32n) % 3n)]
        : seeded;
    const looseness = Math.min(1, Math.max(0, 1 - (Number.isFinite(rigorUnit) ? rigorUnit : 0.5)));
    let radius = 20;
    let corona = [];
    let ring = null;
    let bands = null;
    let craters = [];
    if (bodyType === 0) {
      radius = rng.between(16.0, 20.0);
      const spikes = 2 * (7 + rng.below(5));
      const reach = rng.between(7.0, 11.0);
      for (let i = 0; i < spikes; i += 1) {
        const tip = i % 2 === 0 ? reach : reach * 0.35;
        corona.push(radius + tip * (1.0 + 0.45 * looseness * rng.signed()));
      }
    } else if (bodyType === 1) {
      radius = rng.between(15.5, 18.0);
      ring = {
        tilt: rng.between(-28.0, 28.0),
        rx: radius * rng.between(1.75, 2.0),
        ry: radius * rng.between(0.32, 0.5),
      };
    } else if (bodyType === 2) {
      radius = rng.between(22.0, 27.0);
      const count = 3 + rng.below(3);
      const step = (2.0 * radius) / (count + 1.0);
      const edges = [];
      for (let i = 0; i < count; i += 1) {
        const centre = -radius + step * (i + 1.0) + step * 0.35 * looseness * rng.signed();
        const half = step * (0.22 + 0.18 * looseness * rng.unit());
        edges.push([centre - half, centre + half]);
      }
      bands = { edges, tilt: rng.between(-18.0, 18.0) };
    } else {
      radius = rng.between(21.0, 26.0);
      const count = 3 + rng.below(2) + Math.round(looseness * 3.0);
      for (let attempt = 0; attempt < count * 8; attempt += 1) {
        if (craters.length === count) break;
        const r = radius * rng.between(0.1, 0.12 + 0.12 * (1.0 - looseness * 0.5));
        const reach = (radius - r - 1.5) * Math.sqrt(rng.unit());
        const angle = rng.unit() * Math.PI * 2;
        const x = reach * Math.cos(angle);
        const y = reach * Math.sin(angle);
        const clear = craters.every((c) => Math.hypot(c[0] - x, c[1] - y) > c[2] + r + 1.0);
        if (clear) craters.push([x, y, r]);
      }
    }
    const shade = rng.between(0.45, 0.75);
    const orbitCount = 1 + rng.below(2);
    const orbits = [];
    for (let i = 0; i < orbitCount; i += 1) orbits.push(2 + rng.below(9));
    const moonCount = rng.below(2);
    const moons = [];
    for (let i = 0; i < moonCount; i += 1) {
      const angle = rng.unit() * Math.PI * 2;
      moons.push({ angle, radius: 38.0, size: rng.between(2.2, 3.4) });
    }
    const motes = [];
    for (let i = 0; i < 3; i += 1) {
      const angle = rng.unit() * Math.PI * 2;
      const dist = 12.0 + 20.0 * rng.unit();
      motes.push({ x: dist * Math.cos(angle), z: dist * Math.sin(angle), r: 1.0 + rng.unit() });
    }
    const rockyTilt = rng.between(-24.0, 24.0);
    return { bodyType, radius, shade, rockyTilt, corona, ring, bands, craters, orbits, moons, motes };
  }

  function stripVariantSuffix(seed) {
    const idx = seed.lastIndexOf("#");
    if (idx <= 0 || idx >= seed.length - 1) return seed;
    const suffix = seed.slice(idx + 1);
    return /^[0-9]+$/.test(suffix) ? seed.slice(0, idx) : seed;
  }

  function craftPersonaSeed(baseSeed, rank, rigorUnit, bodyName, moonsCount, variantNum) {
    const rawBase = stripVariantSuffix(String(baseSeed || "genesis")) || "genesis";
    const v = Math.max(0, Math.min(999, Number(variantNum) || 0));
    if (rank === "sun" || (!bodyName && moonsCount === null)) {
      return v === 0 ? rawBase : `${rawBase}#${v}`;
    }
    const targetType =
      bodyName === "ringed" ? 1 : bodyName === "banded" ? 2 : bodyName === "cratered" ? 3 : null;
    let matched = 0;
    for (let k = 0; k < 32768; k += 1) {
      const candidate = k === 0 ? rawBase : `${rawBase}#${k}`;
      const shape = sigilShape3D(candidate, "orbiter", rigorUnit);
      const bodyOk = targetType === null || shape.bodyType === targetType;
      const moonsOk = moonsCount === null || shape.moons.length === moonsCount;
      if (bodyOk && moonsOk) {
        if (matched === v) return candidate;
        matched += 1;
      }
    }
    return rawBase;
  }

  // Restraint is the style: hairlines in the cosmos ink, depth told by opacity alone, one
  // desaturated accent per agent. Every fragment is premultiplied and blended normally: the sky
  // veils the night, it never adds light to it.

  const SKY_VERTEX = `
    varying vec2 vNdc;
    void main() {
      vNdc = position.xy;
      gl_Position = vec4(position.xy, 0.999, 1.0);
    }
  `;

  const SKY_FRAGMENT = `
    uniform sampler2D uNoiseTex;
    uniform sampler2D uSkyCacheTex;
    uniform float uUseSkyCache;
    uniform vec3 uCamPos;
    uniform vec3 uCamForward;
    uniform vec3 uCamRight;
    uniform vec3 uCamUp;
    uniform float uTanHalfFov;
    uniform float uAspect;
    uniform vec2 uViewShift;
    uniform vec3 uSunPos;
    uniform vec3 uSunColour;
    uniform vec3 uInk;
    uniform float uTime;
    uniform float uFade;
    uniform float uIntro;
    varying vec2 vNdc;

    const mat3 SKY_M3 = mat3(0.00, 0.80, 0.60, -0.80, 0.36, -0.48, -0.60, -0.48, 0.64);

    vec3 skyHash33(vec3 p) {
      p = fract(p * vec3(0.1031, 0.1030, 0.0973));
      p += dot(p, p.yxz + 33.33);
      return fract((p.xxy + p.yxx) * p.zyx);
    }

    float skyNoise3(vec3 x) {
      vec3 i = floor(x);
      vec3 f = fract(x);
      f = f * f * (3.0 - 2.0 * f);
      vec2 uv = (i.xy + vec2(37.0, 239.0) * i.z) + f.xy;
      vec2 rg = texture2D(uNoiseTex, (uv + 0.5) * 0.00390625).xy;
      return mix(rg.x, rg.y, f.z);
    }

    /* Fast 3-octave fBm for galactic nebula and molecular absorption dust lanes */
    float fbm3_sky(vec3 p) {
      float s = 0.5000 * skyNoise3(p);
      p = SKY_M3 * p * 2.02;
      s += 0.2500 * skyNoise3(p);
      p = SKY_M3 * p * 2.03;
      s += 0.1250 * skyNoise3(p);
      return s / 0.875;
    }

    vec3 skyRotY(vec3 v, float a) {
      float c = cos(a);
      float s = sin(a);
      return vec3(v.x * c + v.z * s, v.y, -v.x * s + v.z * c);
    }

    /* Pinpoint 3D cell starfield on the celestial sphere (zero textures, zero raymarching) */
    vec3 starLayer(vec3 rd, float scale, float threshold, float galMask, float time) {
      vec3 starGrid = rd * scale;
      vec3 cellId = floor(starGrid);
      vec3 cellUv = fract(starGrid) - 0.5;
      vec3 starHash = skyHash33(cellId);
      float localThresh = threshold - 0.055 * galMask;
      if (starHash.x <= localThresh) return vec3(0.0);

      vec3 jitter = fract(starHash.yzx * vec3(13.7, 29.3, 41.1)) - 0.5;
      vec3 starPos = jitter * 0.46;
      vec3 dVec = cellUv - starPos;
      float d2 = dot(dVec, dVec);
      float pxRad = clamp(scale * uTanHalfFov * 0.0018, 0.042, 0.13);
      float maxStarR = pxRad * 2.4;
      if (d2 >= maxStarR * maxStarR) return vec3(0.0);
      float d = sqrt(d2);

      float normX = clamp((starHash.x - localThresh) / max(1.0 - localThresh, 1e-3), 0.0, 1.0);
      float nx2 = normX * normX;
      float nx4 = nx2 * nx2;
      float nx7 = nx4 * nx2 * normX;
      float nx8 = nx4 * nx4;
      float brightness = nx7 * 0.52 + 0.035;
      float twinkle = 0.88 + 0.12 * sin(time * (1.1 + starHash.y * 2.2) + starHash.z * 62.83);
      float core = smoothstep(pxRad * 1.25, pxRad * 0.10, d);
      float halo = smoothstep(maxStarR, pxRad * 0.25, d) * nx8 * 0.28;
      float profile = core + halo;

      vec3 coolStar = vec3(0.64, 0.78, 0.98);
      vec3 warmStar = vec3(0.98, 0.84, 0.66);
      vec3 starColor = starHash.y < 0.65
        ? mix(coolStar, uInk, starHash.y / 0.65)
        : mix(uInk, warmStar, (starHash.y - 0.65) / 0.35);
      return starColor * profile * brightness * twinkle;
    }

    vec3 skyAces(vec3 x) {
      return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), 0.0, 1.0);
    }

    void main() {
      if (uUseSkyCache > 0.5) {
        gl_FragColor = texture2D(uSkyCacheTex, vNdc * 0.5 + 0.5) * uIntro;
        return;
      }
      vec2 uv = vNdc + uViewShift;
      vec3 rd = normalize(
        uCamForward +
        (uv.x * uAspect * uCamRight + uv.y * uCamUp) * uTanHalfFov
      );

      /* 1. Dark Forest abyssal void: pitch-black, silent, fathomless space */
      vec3 skyColor = vec3(0.0002, 0.0003, 0.0008);
      float presence = 0.32 + 0.68 * uFade;

      /* 2. Somber Milky Way scar + deep cold molecular absorption dust rifts */
      vec3 galNormal = normalize(vec3(0.32, 0.80, -0.51));
      float galDist = abs(dot(rd, galNormal));
      float galMask = exp(-galDist * 5.0);
      if (galMask > 0.045) {
        float galNoise = fbm3_sky(rd * 3.4);
        float dustLanes = smoothstep(0.24, 0.62, fbm3_sky(rd * 7.2 + vec3(1.7, -3.1, 2.4)));
        float galFade = smoothstep(0.045, 0.09, galMask);
        float nebulaIntensity = galMask * galFade * galNoise * (1.0 - dustLanes * 0.92);
        vec3 deepGal = vec3(0.0014, 0.0026, 0.0058);
        vec3 midGal = vec3(0.0038, 0.0068, 0.0135);
        vec3 coreGal = vec3(0.0065, 0.0098, 0.0165);
        vec3 nebulaColor = mix(deepGal, midGal, smoothstep(0.28, 0.74, galNoise));
        nebulaColor = mix(nebulaColor, coreGal, pow(galMask, 3.5) * smoothstep(0.58, 0.90, galNoise) * 0.38);
        skyColor += nebulaColor * nebulaIntensity * presence;
      }

      /* 3. Helios central sanctuary glow: warm amber aura hugging the outer corona while preserving the black cavity */
      vec3 toSun = uSunPos - uCamPos;
      float distCamSun = length(toSun);
      float bSun = dot(-toSun, rd);
      float dSunWorld = bSun < 0.0 ? sqrt(max(0.0, dot(toSun, toSun) - bSun * bSun)) : distCamSun;

      float cMax = max(uSunColour.r, max(uSunColour.g, uSunColour.b));
      float cMin = min(uSunColour.r, min(uSunColour.g, uSunColour.b));
      vec3 sunHue = clamp((uSunColour - cMin * 0.75) / max(cMax - cMin * 0.75, 1e-4), 0.0, 1.0);
      vec3 beaconCol = mix(sunHue, vec3(0.98, 0.62, 0.24), 0.48);
      float beaconInner = exp(-dSunWorld * 1.85) * 0.075 * smoothstep(2.15, 0.25, dSunWorld);
      skyColor += beaconCol * beaconInner * (0.45 + 0.55 * uFade);

      /* 4. Two-tier pinpoint 3D cell starfield (veiled right inside Helios's corona) */
      float glareVeil = smoothstep(0.55, 1.55, dSunWorld);
      vec3 stars =
        starLayer(rd, 250.0, 0.91, galMask, uTime) * 0.68 +
        starLayer(skyRotY(rd, 1.17), 168.0, 0.945, galMask, uTime) * 0.95;
      skyColor += stars * glareVeil * presence;

      vec3 finalCol = skyAces(skyColor);
      float a = clamp(0.985 * uIntro, 0.0, 0.985);
      if (a < 0.003) discard;
      gl_FragColor = vec4(finalCol * a, a);
    }
  `;

  const MAX_PLANETS = 12;

  const DISC_VERTEX = `
    varying vec3 vWorld;
    varying vec3 vViewPos;
    void main() {
      vec4 world = modelMatrix * vec4(position, 1.0);
      vWorld = world.xyz;
      vec4 viewPos = viewMatrix * world;
      vViewPos = viewPos.xyz;
      gl_Position = projectionMatrix * viewPos;
    }
  `;

  const DISC_FRAGMENT = `
    uniform sampler2D uNoiseTex;
    uniform vec4 uPlanets[12];
    uniform vec4 uPlanetDirAngle[12];
    uniform float uPlanetLit[12];
    uniform int uPlanetCount;
    uniform float uInnerRadius;
    uniform float uOuterRadius;
    uniform vec3 uStarColor;
    uniform vec3 uInk;
    uniform float uClock;
    uniform float uTime;
    uniform float uFade;
    varying vec3 vWorld;
    varying vec3 vViewPos;

    /* Golden-angle 3D orthonormal rotation (Ry(0.31) * Rx(0.47) * Rz(2.39996323)):
     * zero axis-aligned zeros so octaves never project onto horizontal/vertical lines */
    const mat3 DISC_M3 = mat3(
      -0.60889828,  0.60224867,  0.51627651,
      -0.74516380, -0.65741782, -0.11195965,
       0.27198192, -0.45288261,  0.84907443
    );

    vec3 discHash33(vec3 p3) {
      p3 = fract(p3 * vec3(0.1031, 0.1030, 0.0973));
      p3 += dot(p3, p3.yxz + 33.33);
      return fract((p3.xxy + p3.yxx) * p3.zyx) - 0.5;
    }

    float discNoise3(vec3 x) {
      vec3 s = x * 0.38;
      const float F3 = 0.33333333;
      const float G3 = 0.16666667;
      vec3 i = floor(s + dot(s, vec3(F3)));
      vec3 x0 = s - i + dot(i, vec3(G3));
      vec3 g = step(x0.yzx, x0.xyz);
      vec3 l = 1.0 - g;
      vec3 i1 = min(g.xyz, l.zxy);
      vec3 i2 = max(g.xyz, l.zxy);
      vec3 x1 = x0 - i1 + G3;
      vec3 x2 = x0 - i2 + 2.0 * G3;
      vec3 x3 = x0 - 0.5;
      vec4 w = max(0.6 - vec4(dot(x0, x0), dot(x1, x1), dot(x2, x2), dot(x3, x3)), 0.0);
      w *= w;
      w *= w;
      vec4 d = vec4(
        dot(discHash33(i), x0),
        dot(discHash33(i + i1), x1),
        dot(discHash33(i + i2), x2),
        dot(discHash33(i + 1.0), x3)
      );
      return clamp(0.5 + 35.0 * dot(w, d), 0.0, 1.0);
    }

    float discFbm4(vec3 p) {
      float s = 0.5000 * discNoise3(p);
      p = DISC_M3 * p * 2.03 + vec3(1.73, -2.41, 0.89);
      s += 0.2500 * discNoise3(p);
      p = DISC_M3 * p * 2.05 + vec3(-1.37, 2.19, -0.67);
      s += 0.1250 * discNoise3(p);
      p = DISC_M3 * p * 2.07 + vec3(2.11, 1.29, -1.53);
      s += 0.0625 * discNoise3(p);
      return s / 0.9375;
    }

    float discFbm3(vec3 p) {
      float s = 0.5000 * discNoise3(p);
      p = DISC_M3 * p * 2.03 + vec3(1.73, -2.41, 0.89);
      s += 0.2500 * discNoise3(p);
      p = DISC_M3 * p * 2.05 + vec3(-1.37, 2.19, -0.67);
      s += 0.1250 * discNoise3(p);
      return s / 0.875;
    }

    float discFbm2(vec3 p) {
      float s = 0.5000 * discNoise3(p);
      p = DISC_M3 * p * 2.03 + vec3(1.73, -2.41, 0.89);
      s += 0.2500 * discNoise3(p);
      return s / 0.75;
    }

    void main() {
      if (uFade < 0.002 || uPlanetCount <= 0) discard;
      float r = length(vWorld.xz);
      float maxR = max(uOuterRadius * 1.65, 7.2);
      if (r < 0.85 || r > maxR) discard;

      float theta = atan(vWorld.z, vWorld.x);
      /* Radial envelope: wide pitch-black inner sanctuary + continuous smoky-ochre torus + soft outer fade */
      float beltStart = max(2.95, uInnerRadius * 0.96);
      float beltPeak = beltStart + max(0.98, (uOuterRadius - beltStart) * 0.42);
      float innerClear = smoothstep(beltStart * 0.90, beltStart * 1.26, r);
      float visOuterR = max(uOuterRadius * 1.63, 6.75);
      float outerSigma = max(1.62, (visOuterR - beltPeak) * 0.50);
      float outerDelta = max(0.0, r - beltPeak) / outerSigma;
      float rimGuard = smoothstep(visOuterR, visOuterR * 0.68, r);
      float outerFall = exp(-pow(outerDelta, 1.60)) * rimGuard * rimGuard;
      float mainTorus = innerClear * outerFall;
      bool inTorusZone = mainTorus > 0.001;
      /* Isotropic Euclidean screen-space gradient (avoids L1 Manhattan 41% narrowing at 12h/6h ellipse apexes) */
      float drPx = max(length(vec2(dFdx(r), dFdy(r))), 0.0035);
      float aaWidth = max(drPx * 1.78, 0.006);

      /* Two whisper-faint inner sanctuary resonance hairlines inside the black cavity */
      float uRes1 = abs(r - beltStart * 0.56) / (aaWidth * 1.05);
      float uRes2 = abs(r - beltStart * 0.78) / (aaWidth * 1.05);
      float rawRes1 = exp(-uRes1 * uRes1 * 2.35) * (1.0 - smoothstep(0.65, 1.0, uRes1));
      float rawRes2 = exp(-uRes2 * uRes2 * 2.35) * (1.0 - smoothstep(0.65, 1.0, uRes2));
      float innerRes = max(rawRes1, rawRes2);
      float innerZ = clamp(vWorld.z / max(r, 0.1), -1.0, 1.0);
      float totalOrbitLine = innerRes * mix(0.04, 0.15, 0.5 + 0.5 * innerZ);
      if (!inTorusZone && totalOrbitLine < 0.001 && r < min(beltStart * 0.88, uInnerRadius - aaWidth * 3.0)) discard;

      /* Unified cosmic orbital flow (locked to uBaseOmega = 2*pi/600 with 120-deg initial dephasing
       * at uClock=0, gentle 15-25% layer drift, and isotropic 3D Simplex cloud breathing) */
      float angMacro = theta + 0.7853982 + uClock * 0.0104719755;
      float angMed = theta + 2.8797933 + uClock * 0.0118;
      float angFine = theta + 4.9741884 + uClock * 0.0131;
      vec2 rotMacro = vec2(cos(angMacro), sin(angMacro)) * r;
      vec2 rotMed = vec2(cos(angMed), sin(angMed)) * r;
      vec2 rotFine = vec2(cos(angFine), sin(angFine)) * r;
      vec3 qMacro = vec3(rotMacro * 0.42, 1.35 + uTime * 0.0075);
      vec3 warp = vec3(0.0);
      float density = 0.0;
      float ridgeLight = 0.0;
      float fbmMed = 0.5;
      if (inTorusZone) {
        float wx = discNoise3(qMacro + vec3(1.73, -2.31, 0.8 + uTime * 0.0055));
        vec2 qWarpRot = vec2(
          -0.73736888 * qMacro.x + 0.67549029 * qMacro.y,
          -0.67549029 * qMacro.x - 0.73736888 * qMacro.y
        );
        float wy = discNoise3(vec3(qWarpRot, qMacro.z) + vec3(-3.17, 1.43, 2.1 - uTime * 0.0050));
        warp = vec3((wx - 0.5) * 1.25, (wy - 0.5) * 1.25, (wx - wy) * 0.72);
        float fbmMacro = discFbm4(qMacro * 1.32 + warp * 1.28);
        fbmMed = discFbm2(vec3(rotMed * 1.12, 3.70 - uTime * 0.0095) + warp * 0.88);
        float fbmFine = discNoise3(vec3(rotFine * 2.65, 7.10 + uTime * 0.0125) + warp * 0.85);
        float gritFade = 1.0 - smoothstep(0.018, 0.058, drPx);
        float cloudSignal = fbmMacro * 0.52 + fbmMed * 0.33 + fbmFine * 0.15;
        float cloudTex = smoothstep(0.24, 0.76, cloudSignal);
        float filamentRidge = smoothstep(0.46, 0.78, fbmMed * 0.54 + fbmFine * 0.46);
        float gritTex = 0.78 + 0.28 * gritFade * smoothstep(0.28, 0.76, fbmFine);
        float outerFeather = smoothstep(beltPeak + outerSigma * 0.50, visOuterR * 0.94, r);
        float featheredCloud = mix(cloudTex, cloudTex * 0.62 + 0.15, outerFeather * 0.46);
        density = mainTorus * (0.18 + 0.82 * featheredCloud + 0.18 * filamentRidge * (1.0 - outerFeather * 0.40)) * gritTex;
        ridgeLight = filamentRidge * featheredCloud;
      }

      /* Local planet body clearance & radial shadow cones (no concentric orbital trenches) */
      float grooveMask = 1.0;
      float shadowMask = 1.0;
      float totalOrbitLit = 0.0;
      vec2 dirFrag = vWorld.xz / max(r, 1e-4);

      for (int i = 0; i < 12; i++) {
        if (i >= uPlanetCount) break;
        vec4 pl = uPlanets[i];
        vec2 planetPos = pl.xy;
        float planetOrbitRadius = pl.z;
        float planetBodyRadius = max(pl.w, 0.24);
        vec4 pda = uPlanetDirAngle[i];
        vec2 dirPlanet = pda.xy;
        float pAngle = pda.z;
        float radialDelta = abs(r - planetOrbitRadius);

        /* 1. Local spherical clearance around the planet & 3. Individual anti-aliased orbit hairline */
        if (radialDelta < planetBodyRadius * 2.2 + aaWidth * 2.0) {
          float behindAng = mod(theta - pAngle, 6.2831853);
          float distToPlanet = distance(vWorld.xz, planetPos);
          float wakeRadius = planetBodyRadius * 1.95;
          float planetWake = smoothstep(planetBodyRadius * 0.42, wakeRadius, distToPlanet);
          grooveMask *= mix(0.08, 1.0, planetWake);

          float uLine = radialDelta / aaWidth;
          float rawOrbitLine = exp(-uLine * uLine * 2.35) * (1.0 - smoothstep(0.65, 1.0, uLine));
          if (rawOrbitLine > 0.001) {
            float orbitLine = rawOrbitLine * 1.08;
            float zNorm = clamp(vWorld.z / max(planetOrbitRadius, 0.1), -1.0, 1.0);
            float zFade = mix(0.15, 0.60, 0.5 + 0.5 * zNorm) * 0.52;
            float localWake = exp(-behindAng / 0.524) * smoothstep(planetBodyRadius * 0.75, planetBodyRadius * 1.75, distToPlanet);
            float bodyOcc = smoothstep(planetBodyRadius * 0.72, planetBodyRadius * 1.12, distToPlanet);
            float litBoost = uPlanetLit[i];
            float lineAlpha = orbitLine * (zFade + 0.24 * localWake + 0.32 * litBoost) * bodyOcc;
            totalOrbitLine = max(totalOrbitLine, lineAlpha);
            totalOrbitLit = max(totalOrbitLit, orbitLine * litBoost);
          }
        }

        /* 2. Long, deep radial shadow cone cast outward (r > r_planet) across the dust belt */
        float cosAlign = dot(dirFrag, dirPlanet);
        if (r > planetOrbitRadius - planetBodyRadius * 0.20 && cosAlign > 0.68) {
          float behindR = max(0.0, r - planetOrbitRadius);
          float perpDist = length(vWorld.xz - dirPlanet * dot(vWorld.xz, dirPlanet));
          float coneHalf = planetBodyRadius * 0.90 + behindR * 0.10;
          float shadowCone = smoothstep(coneHalf * 0.35, coneHalf * 1.30, perpDist);
          float radialStart = smoothstep(-planetBodyRadius * 0.12, planetBodyRadius * 0.38, r - planetOrbitRadius);
          float radialFade = exp(-behindR * 0.055);
          shadowMask *= mix(1.0, mix(0.025, 1.0, shadowCone), radialStart * radialFade);
        }
      }

      density *= grooveMask;
      totalOrbitLine *= mix(0.26, 1.0, shadowMask);

      /* Restrained, cinematic dust palette: warm amber-ochre on inner rim -> smoky mineral taupe -> dark slate */
      float rNorm = r / max(beltStart, 2.8);
      float scatterFalloff = 1.92 / (rNorm * rNorm + 0.46);
      float warmSector = 0.58 + 0.42 * clamp(cos(theta * 2.0 - 0.35), -1.0, 1.0);
      vec3 innerOchre = mix(vec3(0.82, 0.61, 0.32), uStarColor * 0.92, 0.32);
      vec3 smokyTaupe = vec3(0.42, 0.37, 0.32);
      vec3 outerCharcoal = mix(vec3(0.18, 0.18, 0.20), uInk * 0.22, 0.20);
      float radialT = clamp((r - beltStart * 0.82) / max(uOuterRadius * 1.25 - beltStart * 0.82, 1.5), 0.0, 1.0);
      vec3 baseTint = radialT < 0.28
        ? mix(innerOchre, smokyTaupe, radialT / 0.28)
        : mix(smokyTaupe, outerCharcoal, (radialT - 0.28) / 0.72);
      vec3 dustTint = mix(smokyTaupe * 0.88, baseTint, warmSector);

      /* Dark molecular dust pockets & absorption veins drifting and morphing inside the belt */
      vec2 veinRot = vec2(
        -0.73736888 * rotMed.x - 0.67549029 * rotMed.y,
         0.67549029 * rotMed.x - 0.73736888 * rotMed.y
      );
      vec3 qVein = vec3(veinRot * 0.78, 5.20 - uTime * 0.0070) + warp * 0.88;
      float darkPocket = inTorusZone
        ? smoothstep(0.50, 0.76, discNoise3(qVein * 1.95 + vec3(4.1, -1.8, 2.7)) * 0.56 + (1.0 - fbmMed) * 0.44) * mainTorus * grooveMask
        : 0.0;
      vec3 crestTint = mix(dustTint, innerOchre * 1.24, ridgeLight * (0.42 + 0.38 * (1.0 - radialT)));
      vec3 rawDustCol = crestTint * density * scatterFalloff * shadowMask * (1.24 + 0.28 * ridgeLight - darkPocket * 0.68);
      vec3 dustCol = 1.0 - exp(-rawDustCol * 1.12);
      float dustAlpha = clamp(density * (0.66 * shadowMask + 0.20) + darkPocket * 0.30, 0.0, 0.86);

      /* Composite whisper-thin individual orbit lines over the dust plane (+ sub-LSB noise dither) */
      vec3 lineCol = mix(mix(uInk * 0.82, smokyTaupe, 0.38), innerOchre * 1.35, totalOrbitLit * 0.55);
      float finalA = clamp(max(dustAlpha, totalOrbitLine) * uFade, 0.0, 0.90);
      if (finalA < 0.002) discard;
      float blueDither = (texture2D(uNoiseTex, gl_FragCoord.xy * 0.00390625).z - 0.5) * 0.0035;
      vec3 finalRgb = max(dustCol * (1.0 - totalOrbitLine * 0.50) + lineCol * totalOrbitLine + blueDither * dustAlpha, 0.0);
      gl_FragColor = vec4(finalRgb * uFade, finalA);
    }
  `;

  /* GPU Keplerian Low-Poly Asteroids (InstancedMesh) & Fine Micro-Debris (Points) */
  const ASTEROID_VERTEX = `
    uniform float uClock;
    uniform float uTime;
    uniform float uBaseOmega;
    uniform float uFocal;
    uniform vec4 uPlanets[12];
    uniform vec4 uPlanetDirAngle[12];
    uniform int uPlanetCount;
    uniform float uFade;
    attribute vec4 aOrbit;
    attribute vec4 aSeed;
    varying vec3 vWorld;
    varying vec3 vNormal;
    varying float vShade;
    varying float vLocalAlbedo;
    varying float vRadius;
    varying float vWakeVis;
    varying float vShadowMult;

    vec3 rotAxis(vec3 p, vec3 axis, float angle) {
      float s = sin(angle);
      float c = cos(angle);
      return p * c + cross(axis, p) * s + axis * dot(axis, p) * (1.0 - c);
    }

    void main() {
      if (uFade < 0.003 || uPlanetCount <= 0) {
        gl_Position = vec4(2.0, 2.0, 2.0, 1.0);
        return;
      }
      float r = aOrbit.x;
      float theta0 = aOrbit.y;
      float yOff = aOrbit.z;
      float rockScale = aOrbit.w;

      /* Gentle 15-25% differential orbital drift around uBaseOmega (2*pi/600) */
      float kepFactor = pow(max(r / 3.4, 0.70), -0.22);
      float seedDrift = 0.88 + 0.28 * fract(aSeed.w * 17.3) + 0.10 * (1.0 - clamp((rockScale - 0.0085) / 0.0170, 0.0, 1.0));
      float omega = uBaseOmega * kepFactor * seedDrift;
      float theta = theta0 - omega * uClock;
      vec3 center = vec3(r * cos(theta), yOff, r * sin(theta));

      float wakeVis = 1.0;
      float shadowMult = 1.0;
      vec2 dirFrag = center.xz / max(r, 1e-4);
      for (int i = 0; i < 12; i++) {
        if (i >= uPlanetCount) break;
        vec4 pl = uPlanets[i];
        vec2 planetPos = pl.xy;
        float planetOrbitRadius = pl.z;
        float planetBodyRadius = max(pl.w, 0.24);
        if (abs(r - planetOrbitRadius) < planetBodyRadius * 2.2) {
          float distToPlanet = distance(center.xz, planetPos);
          wakeVis *= smoothstep(planetBodyRadius * 0.95, planetBodyRadius * 2.1, distToPlanet);
        }
        vec2 dirPlanet = uPlanetDirAngle[i].xy;
        float cosAlign = dot(dirFrag, dirPlanet);
        if (r > planetOrbitRadius - planetBodyRadius * 0.2 && cosAlign > 0.68) {
          float behindR = max(0.0, r - planetOrbitRadius);
          float perpDist = length(center.xz - dirPlanet * dot(center.xz, dirPlanet));
          float coneHalf = planetBodyRadius * 0.92 + behindR * 0.105;
          float shadowCone = smoothstep(coneHalf * 0.35, coneHalf * 1.32, perpDist);
          float radialStart = smoothstep(-planetBodyRadius * 0.1, planetBodyRadius * 0.40, r - planetOrbitRadius);
          shadowMult *= mix(1.0, mix(0.03, 1.0, shadowCone), radialStart * exp(-behindR * 0.055));
        }
      }
      if (wakeVis < 0.02) {
        gl_Position = vec4(2.0, 2.0, 2.0, 1.0);
        return;
      }

      /* Sub-pixel conservative rasterization: keep minimum projected diameter >= 1.85 px & conserve energy */
      vec4 viewCenter = viewMatrix * modelMatrix * vec4(center, 1.0);
      float camDist = max(-viewCenter.z, 0.1);
      float minWorldScale = (1.85 * camDist) / max(uFocal * 2.0, 1.0);
      float effScale = max(rockScale, minWorldScale);
      float subpxRatio = clamp(rockScale / max(effScale, 1e-4), 0.38, 1.0);

      /* Dual-axis 3D asteroid tumble (~8s..25s/turn: smaller pebbles spin faster than large boulders) */
      vec3 axis1 = normalize(aSeed.xyz + vec3(1e-4, 0.0, 0.0));
      vec3 refUp = abs(axis1.y) < 0.85 ? vec3(0.0, 1.0, 0.0) : vec3(1.0, 0.0, 0.0);
      vec3 axis2 = normalize(cross(axis1, refUp));
      float sizeNorm = clamp((rockScale - 0.0085) / 0.0170, 0.0, 1.0);
      float seedSpin = fract(aSeed.w * 13.7);
      float spinDir = fract(aSeed.w * 29.3) < 0.5 ? -1.0 : 1.0;
      float spinRate = mix(0.58, 0.25, sizeNorm) + 0.20 * seedSpin;
      float spin1 = uTime * spinRate * spinDir + aSeed.w * 6.2831853;
      float spin2 = uTime * spinRate * (0.47 + 0.16 * fract(aSeed.w * 7.1)) * (-spinDir) + fract(aSeed.w * 5.3) * 6.2831853;

      /* Compact chunky rock proportions (ratio ~1.1 to 1.3 max, never cigar-shaped) */
      vec3 anisotropic = vec3(
        0.96 + 0.22 * fract(aSeed.w * 3.1),
        0.86 + 0.18 * fract(aSeed.w * 7.3),
        0.90 + 0.20 * fract(aSeed.w * 11.9)
      );
      vec3 shapedPos = position * anisotropic * effScale;
      vec3 localPos = rotAxis(rotAxis(shapedPos, axis1, spin1), axis2, spin2);
      vec3 smoothRadNorm = normalize(position / anisotropic);
      vec3 blendedBaseNorm = normalize(mix(smoothRadNorm, normal / anisotropic, 0.42 + 0.50 * subpxRatio));
      vec3 localNorm = rotAxis(rotAxis(blendedBaseNorm, axis1, spin1), axis2, spin2);

      vec3 pObj = normalize(position);
      float mineralBand = sin(pObj.x * 3.8 + pObj.y * 2.9 + aSeed.x * 4.7) * cos(pObj.z * 3.4 - aSeed.y * 3.9);
      float ridgeHighlight = clamp(dot(normal, pObj), 0.0, 1.0);

      vec4 world = modelMatrix * vec4(center + localPos, 1.0);
      vWorld = world.xyz;
      vNormal = normalize(mat3(modelMatrix) * localNorm);
      vShade = aSeed.w;
      vLocalAlbedo = clamp(0.5 + 0.38 * mineralBand + 0.22 * (ridgeHighlight - 0.85), 0.0, 1.0);
      vRadius = r;
      vWakeVis = wakeVis * subpxRatio;
      vShadowMult = shadowMult;
      gl_Position = projectionMatrix * viewMatrix * world;
    }
  `;

  const ASTEROID_FRAGMENT = `
    uniform vec4 uPlanets[12];
    uniform int uPlanetCount;
    uniform vec3 uStarColor;
    uniform vec3 uInk;
    uniform float uFade;
    varying vec3 vWorld;
    varying vec3 vNormal;
    varying float vShade;
    varying float vLocalAlbedo;
    varying float vRadius;
    varying float vWakeVis;
    varying float vShadowMult;

    void main() {
      if (uFade < 0.003 || uPlanetCount <= 0 || vWakeVis < 0.02) discard;
      float r = vRadius;

      /* Derivative-free normal (avoids 2x2 quad dFdx/dFdy facet flickering on 1-4px rocks) */
      vec3 N = normalize(vNormal);
      vec3 L = normalize(-vWorld);
      float ndotl = max(dot(N, L), 0.0);
      float sunFacet = smoothstep(0.08, 0.78, ndotl);
      float rim = pow(clamp(dot(N, L) + 0.18, 0.0, 1.0), 1.80) * (0.45 + 0.55 * (1.0 - abs(N.y)));

      float rFalloff = clamp(2.25 / (r * 0.36 + 0.65), 0.22, 1.15);
      float albedoMod = 0.62 + 0.76 * vLocalAlbedo;
      /* Deep obsidian silhouette body + muted mineral sand/taupe sunlit facet rim */
      vec3 rockDark = vec3(0.015, 0.014, 0.016) * (0.60 + 0.55 * vShade) * (0.82 + 0.36 * vLocalAlbedo);
      vec3 rockMid = vec3(0.24, 0.21, 0.18) * rFalloff * albedoMod;
      vec3 rockRim = mix(vec3(0.68, 0.58, 0.46), uStarColor * 0.78, 0.30) * (0.72 + 0.48 * vShade) * rFalloff * albedoMod;
      vec3 litCol = mix(rockDark, rockMid, sunFacet * 0.78) + rockRim * (pow(ndotl, 1.85) * 0.66 + rim * 0.72);
      vec3 col = mix(rockDark * 0.5, litCol, vShadowMult);
      float a = uFade * vWakeVis * 0.94;
      gl_FragColor = vec4(col * a, a);
    }
  `;

  const DEBRIS_VERTEX = `
    uniform float uClock;
    uniform float uBaseOmega;
    uniform float uFocal;
    uniform vec4 uPlanets[12];
    uniform vec4 uPlanetDirAngle[12];
    uniform int uPlanetCount;
    uniform float uFade;
    attribute vec4 aOrbit;
    attribute vec2 aSeed;
    varying vec3 vWorld;
    varying vec2 vSeed;
    varying float vWakeVis;
    varying float vShadowMult;

    void main() {
      if (uFade < 0.003 || uPlanetCount <= 0) {
        gl_Position = vec4(2.0, 2.0, 2.0, 1.0);
        gl_PointSize = 0.0;
        return;
      }
      float r = aOrbit.x;
      float theta0 = aOrbit.y;
      float yOff = aOrbit.z;
      float pSize = aOrbit.w;

      float kepFactor = pow(max(r / 3.4, 0.70), -0.22);
      float seedDrift = 0.88 + 0.30 * fract(aSeed.x * 19.7 + aSeed.y * 7.3);
      float omega = uBaseOmega * kepFactor * seedDrift;
      float theta = theta0 - omega * uClock;
      vec3 worldPos = vec3(r * cos(theta), yOff, r * sin(theta));

      float wakeVis = 1.0;
      float shadowMult = 1.0;
      vec2 dirFrag = worldPos.xz / max(r, 1e-4);
      for (int i = 0; i < 12; i++) {
        if (i >= uPlanetCount) break;
        vec4 pl = uPlanets[i];
        vec2 planetPos = pl.xy;
        float planetOrbitRadius = pl.z;
        float planetBodyRadius = max(pl.w, 0.24);
        if (abs(r - planetOrbitRadius) < planetBodyRadius * 1.95) {
          float distToPlanet = distance(worldPos.xz, planetPos);
          wakeVis *= smoothstep(planetBodyRadius * 0.78, planetBodyRadius * 1.85, distToPlanet);
        }
        vec2 dirPlanet = uPlanetDirAngle[i].xy;
        float cosAlign = dot(dirFrag, dirPlanet);
        if (r > planetOrbitRadius - planetBodyRadius * 0.2 && cosAlign > 0.68) {
          float behindR = max(0.0, r - planetOrbitRadius);
          float perpDist = length(worldPos.xz - dirPlanet * dot(worldPos.xz, dirPlanet));
          float coneHalf = planetBodyRadius * 0.90 + behindR * 0.10;
          float shadowCone = smoothstep(coneHalf * 0.35, coneHalf * 1.30, perpDist);
          float radialStart = smoothstep(-planetBodyRadius * 0.1, planetBodyRadius * 0.40, r - planetOrbitRadius);
          shadowMult *= mix(1.0, mix(0.03, 1.0, shadowCone), radialStart * exp(-behindR * 0.055));
        }
      }
      if (wakeVis < 0.01) {
        gl_Position = vec4(2.0, 2.0, 2.0, 1.0);
        gl_PointSize = 0.0;
        return;
      }

      vec4 world = modelMatrix * vec4(worldPos, 1.0);
      vWorld = world.xyz;
      vSeed = aSeed;
      vec4 view = viewMatrix * world;
      gl_Position = projectionMatrix * view;
      /* Sub-pixel anti-aliasing kernel: keep point sprite >= 2.8 px so it spans a 3x3 pixel neighborhood
       * and conserve energy proportionally so sub-pixel particles glide without pixel-boundary snapping */
      float rawSize = pSize * uFocal / max(-view.z, 0.1);
      float ptSize = clamp(max(rawSize, 2.8), 2.8, 4.0);
      float subpxEnergy = clamp((rawSize / ptSize) * (0.45 + 0.55 * (rawSize / ptSize)), 0.24, 1.0);
      vWakeVis = wakeVis * subpxEnergy;
      vShadowMult = shadowMult;
      gl_PointSize = ptSize;
    }
  `;

  const DEBRIS_FRAGMENT = `
    uniform vec4 uPlanets[12];
    uniform int uPlanetCount;
    uniform vec3 uStarColor;
    uniform vec3 uInk;
    uniform float uFade;
    varying vec3 vWorld;
    varying vec2 vSeed;
    varying float vWakeVis;
    varying float vShadowMult;

    void main() {
      if (uFade < 0.003 || uPlanetCount <= 0 || vWakeVis < 0.01) discard;
      vec2 pc = gl_PointCoord - 0.5;
      float d2 = dot(pc, pc) * 4.0;
      if (d2 > 1.0) discard;

      float r = length(vWorld.xz);
      /* Smooth C2 quadratic-squared reconstruction filter (Partition of Unity across pixel centers) */
      float om = 1.0 - d2;
      float profile = om * om;
      float rFalloff = clamp(1.95 / (r * 0.36 + 0.70), 0.18, 1.05);
      vec3 warmSpeck = mix(vec3(0.58, 0.50, 0.38), uStarColor * 0.75, 0.25);
      vec3 darkClast = vec3(0.03, 0.028, 0.032);
      vec3 coolSpeck = mix(vec3(0.42, 0.40, 0.38), uInk, 0.25);
      bool isDarkGrain = vSeed.y < 0.28;
      vec3 baseSpeck = isDarkGrain
        ? darkClast
        : mix(coolSpeck, warmSpeck, (vSeed.y - 0.28) / 0.72) * (0.34 + 0.66 * vSeed.x) * rFalloff * vShadowMult;
      float a = profile * (isDarkGrain ? 0.65 : (0.26 + 0.48 * vSeed.x)) * vWakeVis * uFade;
      if (a < 0.003) discard;
      gl_FragColor = vec4(baseSpeck * a, a);
    }
  `;

  const RING_VERTEX = `
    varying vec3 vWorld;
    void main() {
      vec4 world = modelMatrix * vec4(position, 1.0);
      vWorld = world.xyz;
      gl_Position = projectionMatrix * viewMatrix * world;
    }
  `;

  const RING_FRAGMENT = `
    uniform float uRadius;
    uniform float uPhase;
    uniform float uPeriod;
    uniform float uBodies;
    uniform float uClock;
    uniform float uLit;
    uniform float uFade;
    uniform vec3 uInk;
    varying vec3 vWorld;
    void main() {
      float r = length(vWorld.xz);
      float d = abs(r - uRadius);
      float pixel = max(length(vec2(dFdx(r), dFdy(r))), 1e-4);
      float uRingLine = d / (pixel * 1.78);
      float line = exp(-uRingLine * uRingLine * 2.35) * (1.0 - smoothstep(0.65, 1.0, uRingLine)) * 1.08;
      if (line <= 0.001) discard;
      float angle = atan(vWorld.z, vWorld.x);
      float slot = 6.2831853 / uBodies;
      float lead = uPhase - 6.2831853 * uClock / uPeriod;
      float behind = mod(angle - lead, slot) * uRadius;
      float wake = exp(-behind / 0.9);
      float near = mix(0.35, 1.0, 0.5 + 0.5 * clamp(vWorld.z / max(uRadius, 0.1), -1.0, 1.0));
      float a = line * (0.14 + 0.10 * wake + 0.24 * uLit) * near * uFade;
      gl_FragColor = vec4(uInk * a, a);
    }
  `;

  const CORONA_VERTEX = `
    varying vec2 vUv;
    void main() {
      vUv = uv;
      gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0);
    }
  `;

  const CORONA_FRAGMENT = `
    uniform float uFade;
    uniform float uTime;
    uniform float uSpikes;
    uniform vec3 uColour;
    varying vec2 vUv;
    void main() {
      vec2 p = vUv * 2.0 - 1.0;
      float r = length(p);
      float ang = atan(p.y, p.x);
      float ray = 0.5 + 0.5 * cos(ang * uSpikes - uTime * 0.8);
      float flare = exp(-r * r * (5.2 - 1.4 * ray)) * 0.34;
      float a = (flare + exp(-r * 3.2) * 0.09) * smoothstep(1.0, 0.5, r) * uFade;
      if (a < 0.002) discard;
      gl_FragColor = vec4(uColour * a, a);
    }
  `;

  const HALO_VERTEX = `
    uniform float uTime;
    uniform float uFade;
    uniform float uFocal;
    attribute float aSize;
    attribute float aPhase;
    attribute float aLit;
    attribute vec3 aColour;
    varying vec3 vColour;
    varying float vAlpha;
    varying float vLit;
    void main() {
      vec4 view = modelViewMatrix * vec4(position, 1.0);
      gl_Position = projectionMatrix * view;
      gl_PointSize = aSize * (1.35 + 0.35 * aLit) * uFocal / max(-view.z, 0.1);
      vColour = aColour;
      vLit = aLit;
      vAlpha = uFade * aLit * 0.18;
    }
  `;

  const HALO_FRAGMENT = `
    varying vec3 vColour;
    varying float vAlpha;
    varying float vLit;
    void main() {
      if (vLit < 0.01) discard;
      float d = length(gl_PointCoord - 0.5) * 2.0;
      float a = exp(-d * d * 6.5) * vAlpha * (1.0 - smoothstep(0.75, 1.0, d));
      if (a < 0.002) discard;
      gl_FragColor = vec4(vColour * a, a);
    }
  `;

  /* Petrova Line: taut 3D orbital geodesic with incandescent core, crimson corona & sparkling astrophage swarm. */
  const PETROVA_VERTEX = `
    uniform vec3 uStart;
    uniform vec3 uControl;
    uniform vec3 uEnd;
    uniform vec3 uCamPos;
    uniform float uWidth;
    varying vec2 vUv;
    void main() {
      float u = clamp(position.x + 0.5, 0.0, 1.0);
      float s = position.y;
      float om = 1.0 - u;
      vec3 curvePos = om * om * uStart + 2.0 * om * u * uControl + u * u * uEnd;
      vec3 tangent = 2.0 * om * (uControl - uStart) + 2.0 * u * (uEnd - uControl);
      float tLen = max(length(tangent), 1e-4);
      vec3 T = tangent / tLen;
      vec3 V = normalize(uCamPos - curvePos);
      vec3 side = cross(T, V);
      float sLen = length(side);
      vec3 B = sLen > 1e-4 ? side / sLen : vec3(0.0, 1.0, 0.0);
      vec3 world = curvePos + B * (s * uWidth);
      vUv = vec2(u, s);
      gl_Position = projectionMatrix * viewMatrix * vec4(world, 1.0);
    }
  `;

  const PETROVA_FRAGMENT = `
    uniform vec3 uColA;
    uniform vec3 uColB;
    uniform vec3 uInk;
    uniform float uArcLen;
    uniform float uTime;
    uniform float uActivity;
    uniform float uSeed;
    uniform float uFade;
    uniform float uInbound;
    uniform float uHead;
    uniform float uTail;
    varying vec2 vUv;

    float petrovaHash12(vec2 p) {
      vec3 p3 = fract(vec3(p.xyx) * 0.1031);
      p3 += dot(p3, p3.yzx + 33.33);
      return fract((p3.x + p3.y) * p3.z);
    }

    vec2 petrovaHash22(vec2 p) {
      vec3 p3 = fract(vec3(p.xyx) * vec3(0.1031, 0.1030, 0.0973));
      p3 += dot(p3, p3.yzx + 33.33);
      return fract((p3.xx + p3.yz) * p3.zy);
    }

    float petrovaNoise2(vec2 x) {
      vec2 i = floor(x);
      vec2 f = fract(x);
      vec2 w = f * f * (3.0 - 2.0 * f);
      float a = mix(petrovaHash12(i + vec2(0.0, 0.0)), petrovaHash12(i + vec2(1.0, 0.0)), w.x);
      float b = mix(petrovaHash12(i + vec2(0.0, 1.0)), petrovaHash12(i + vec2(1.0, 1.0)), w.x);
      return mix(a, b, w.y);
    }

    float petrovaFbm(vec2 p) {
      float s = 0.55 * petrovaNoise2(p);
      p = mat2(0.80, -0.60, 0.60, 0.80) * p * 2.03;
      s += 0.30 * petrovaNoise2(p);
      p = mat2(0.80, -0.60, 0.60, 0.80) * p * 2.05;
      s += 0.15 * petrovaNoise2(p);
      return s;
    }

    /* Isotropic circular pinpoint sparks & embers advected along the Petrova corridor */
    vec2 petrovaSparkLayer(vec2 metricPos, float density, float sharpness, float timePhase) {
      vec2 id = floor(metricPos);
      vec2 f = fract(metricPos) - 0.5;
      vec2 h = petrovaHash22(id);
      float sparkOn = step(1.0 - density, h.x);
      vec2 cellShift = (petrovaHash22(id + vec2(7.3, 19.1)) - 0.5) * 0.68;
      vec2 dVec = f - cellShift;
      float d2 = dot(dVec, dVec);
      float twinkle = 0.52 + 0.48 * sin(timePhase + h.y * 6.2831853);
      float core = exp(-d2 * sharpness) * sparkOn * twinkle;
      float halo = exp(-d2 * (sharpness * 0.25)) * sparkOn * twinkle * 0.48;
      return vec2(core, halo);
    }

    void main() {
      float u = clamp(vUv.x, 0.0, 1.0);
      float v = vUv.y;
      /* Single concentrated core (|v| <= 0.22) reaches at full intensity right into both limbs (u=0 and u=1),
       * while the outer crimson wings (|v| > 0.22) taper smoothly so they never form a flat cut at the ends */
      float wingExcess = max(0.0, abs(v) - 0.22);
      float uStartCap = -0.035 + 0.65 * wingExcess * wingExcess;
      float uEndCap = 1.035 - 0.65 * wingExcess * wingExcess;
      float endTaper = smoothstep(uStartCap, uStartCap + 0.032, u) * smoothstep(uEndCap, uEndCap - 0.032, u);
      /* Phase 1: Inbound hungry swarm (Planet u=1 -> Helios u=0) governed by uInbound (0 -> 1) */
      float inFront = (1.0 - uInbound) * 1.16 - 0.14 + 0.40 * wingExcess * wingExcess;
      float inboundMask = smoothstep(inFront - 0.12, inFront, u) * step(0.001, uInbound);
      /* Phase 2: Outbound 1.5 MJ supercharged wave (Helios u=0 -> Planet u=1) governed by uHead (0 -> 1) */
      float hLead = uHead * 1.18 - 0.02 - 0.45 * wingExcess * wingExcess;
      float headMask = smoothstep(hLead, hLead - 0.14, u) * step(0.001, uHead);
      /* Hover-out drain from Helios (u=0) into the planetary CO2 nursery (u=1) governed by uTail (0 -> 1) */
      float tTrail = uTail * 1.18 - 0.16 + 0.35 * wingExcess * wingExcess;
      float tailMask = smoothstep(tTrail, tTrail + 0.16, u);
      float streamEnv = endTaper * tailMask * max(inboundMask * 0.62, headMask);
      if (streamEnv < 0.002 || uFade < 0.002) discard;

      float flow = uTime * (0.28 + 0.38 * uActivity);
      float lSafe = max(uArcLen, 0.8);

      /* Cohesive plasma plume envelope: finer ruby magnetic filament during Phase 1, widening into the full 1.5 MJ highway in Phase 2 */
      float baseFan = 0.36 + 0.52 * smoothstep(0.0, 0.88, u) + 0.12 * smoothstep(0.82, 1.0, u);
      float fanWidth = baseFan * mix(0.60, 1.0, headMask);
      float v2 = v * v;
      float vScaled = v / fanWidth;
      float vScaled2 = vScaled * vScaled;

      /* Bidirectional clumpy astrophage plasma density: clumpA flows Helios -> Planet (-flow), clumpB flows Planet -> Helios (+flow) */
      float clumpOut = petrovaFbm(vec2(u * lSafe * 2.6 - flow * 3.2 + uSeed, v * 3.0 + uSeed));
      float clumpIn = petrovaFbm(vec2(u * lSafe * 5.2 + flow * 4.2 + uSeed * 2.7, v * 5.5 - uSeed));
      float clumpA = mix(clumpIn, clumpOut, headMask);
      float clumpB = mix(clumpOut, clumpIn, 0.65);
      float coreClump = clamp(clumpA * 0.62 + clumpB * 0.38, 0.0, 1.0);
      float coreMod = 0.78 + 0.68 * smoothstep(0.22, 0.78, coreClump) * (1.0 + 0.35 * uActivity);

      /* Single concentrated core: tighter ruby filament in Phase 1, blazing incandescent core in Phase 2 */
      float vWobble = (clumpA - 0.5) * 0.026 * sin(u * 3.14159265);
      float dCore = v - vWobble;
      float dCore2 = dCore * dCore;
      float impactBloom = (1.0 + 0.28 * smoothstep(0.14, 0.0, u) + 0.38 * smoothstep(0.84, 1.0, u)) * mix(0.76, 1.0, headMask);
      float coreSharpness = 185.0 / (impactBloom * impactBloom);
      float sheathSharpness = 24.0 / (impactBloom * impactBloom);
      float hotCore = exp(-dCore2 * coreSharpness) * coreMod;
      float innerSheath = exp(-dCore2 * sheathSharpness) * (0.82 + 0.52 * coreClump);
      /* Taper outer crimson corona near both limbs so the spherical chromosphere/bow-shock shapes the contact halo */
      float coronaEndFade =
        (1.0 - 0.68 * smoothstep(0.22, 0.02, u) * smoothstep(0.18, 0.58, abs(v))) *
        (1.0 - 0.72 * smoothstep(0.74, 0.98, u) * smoothstep(0.18, 0.58, abs(v)));
      float crimsonCorona = exp(-vScaled2 * 4.0) * (0.54 + 0.38 * clumpA) * coronaEndFade;

      /* Bidirectional astrophage spark highway: sFine & sHero propel Helios -> Planet (-flow), sMed migrates Planet -> Helios (+flow) */
      vec2 metricUv = vec2(u * lSafe, v * 0.42);
      float outerCloud = exp(-vScaled2 * 2.2);
      float midCloud = exp(-vScaled2 * 4.6);
      float innerCloud = exp(-dCore2 * 14.0);

      vec2 sFine = petrovaSparkLayer(
        metricUv * 22.0 + vec2(-flow * 6.5, uSeed * 11.3),
        0.70,
        16.0,
        uTime * 3.4 + uSeed
      ) * headMask;
      vec2 sMed = petrovaSparkLayer(
        metricUv * 13.0 + vec2(flow * 4.8 + 13.7, -uSeed * 7.1),
        0.62,
        18.0,
        uTime * 4.3 + uSeed * 2.1
      ) * inboundMask;
      vec2 sHero = petrovaSparkLayer(
        metricUv * 7.5 + vec2(-flow * 3.4 + 29.3, uSeed * 5.9),
        0.46,
        20.0,
        uTime * 5.1
      ) * headMask;

      float impactBoost = 1.0 + 0.45 * smoothstep(0.28, 0.02, u) + 0.75 * smoothstep(0.58, 0.96, u);
      float sparkScale = (1.24 + 0.45 * uActivity) * impactBoost;
      float sparkPinpoints =
        (sFine.x * 1.02 * outerCloud + sMed.x * 1.48 * midCloud + sHero.x * 1.95 * innerCloud) * sparkScale;
      float sparkHalos =
        (sFine.y * 0.92 * outerCloud + sMed.y * 1.24 * midCloud + sHero.y * 1.52 * innerCloud) * sparkScale;

      /* Solar nozzle flare at u=0, Phase-1 inbound ruby spearhead, Phase-2 1.5 MJ spearhead, and planetary mitosis flare at u=1 */
      float uStartDist = u / 0.055;
      float uEndDist = (1.0 - u) / 0.058;
      float frontPos = uHead * 1.04 - 0.02;
      float uFrontDist = (u - frontPos) / 0.068;
      float frontGate = smoothstep(0.01, 0.08, uHead) * smoothstep(0.99, 0.86, uHead);
      float inFrontPos = 1.02 - uInbound * 1.04;
      float uInFrontDist = (u - inFrontPos) / 0.068;
      float inFrontGate = smoothstep(0.01, 0.08, uInbound) * smoothstep(0.99, 0.86, uInbound);
      float limbFlare =
        exp(-uStartDist * uStartDist) * exp(-dCore2 * 26.0) * tailMask * smoothstep(0.82, 0.98, uInbound) * 1.65 +
        exp(-uEndDist * uEndDist) * exp(-dCore2 * 28.0) * (0.25 * inboundMask + 0.75 * headMask) * tailMask * 1.75 +
        exp(-uFrontDist * uFrontDist) * exp(-dCore2 * 22.0) * frontGate * tailMask * 1.35 +
        exp(-uInFrontDist * uInFrontDist) * exp(-dCore2 * 24.0) * inFrontGate * tailMask * 0.75;

      /* Thermal Petrova palette: deep infrared ruby -> Petrova crimson (Phase 1) -> fiery scarlet -> incandescent gold (Phase 2 1.5 MJ) */
      vec3 deepRuby = vec3(0.55, 0.012, 0.020);
      vec3 petrovaCrimson = vec3(0.98, 0.045, 0.032);
      vec3 scarletCore = vec3(1.0, 0.32, 0.05);
      vec3 incandescentGold = vec3(1.0, 0.90, 0.48);

      float hotPeak = hotCore * sqrt(max(hotCore, 0.0));
      float sparkPeak = sparkPinpoints * sqrt(max(sparkPinpoints, 0.0));
      float scarletGain = mix(0.42, 1.0, headMask);
      float goldGain = mix(0.14, 1.0, headMask);

      vec3 radiance =
        deepRuby * (crimsonCorona * 1.18 + sparkHalos * 1.12) +
        petrovaCrimson * (crimsonCorona * 1.15 + innerSheath * 1.22 + sparkHalos * 1.52 + sparkPinpoints * 0.92) +
        scarletCore * (innerSheath * 1.32 + hotCore * 1.12 + sparkPinpoints * 1.62 + limbFlare * 1.25) * scarletGain +
        incandescentGold * (hotPeak * 1.68 + sparkPeak * 1.32 + limbFlare * 1.35) * goldGain;

      float peak = max(radiance.r, max(radiance.g, radiance.b));
      if (peak * streamEnv * uFade < 0.003) discard;

      /* Purely additive handoff at both celestial limbs (u < 0.22 and u > 0.72) */
      float endOcc = smoothstep(0.06, 0.24, u) * smoothstep(0.90, 0.70, u);
      vec3 scaledRad = radiance * streamEnv * (0.35 + 0.65 * uFade);
      vec3 outCol = (1.0 - exp(-scaledRad * 1.42)) * streamEnv * uFade;
      float alpha = clamp((hotCore * 0.38 + innerSheath * 0.22 + crimsonCorona * 0.12 + sparkPinpoints * 0.28) * streamEnv * endOcc * uFade, 0.0, 0.52);
      gl_FragColor = vec4(outCol, alpha);
    }
  `;

  const BODY_VERTEX = `
    uniform float uMaxR;
    varying vec2 vUv;
    void main() {
      float rScale = uMaxR > 0.0 ? uMaxR * 0.625 : 1.0;
      vUv = (uv - 0.5) * rScale + 0.5;
      gl_Position = projectionMatrix * modelViewMatrix * vec4(position.xy * rScale, position.z, 1.0);
    }
  `;

  const GLSL_BODY_UNIFORMS = `
    uniform sampler2D uNoiseTex;
    uniform int uBodyType;
    uniform float uMaxR;
    uniform float uHoop;
    uniform vec3 uColour;
    uniform vec3 uDeep;
    uniform vec3 uInk;
    uniform vec3 uViewDir;
    uniform vec3 uCamRight;
    uniform vec3 uCamUp;
    uniform vec3 uSunDir;
    uniform vec3 uSunColour;
    uniform float uEclipse;
    uniform float uTime;
    uniform float uSpinPhase;
    uniform float uWarmth;
    uniform float uEnergy;
    uniform float uRigor;
    uniform float uShade;
    uniform float uTilt;
    uniform vec4 uStateMix;
    uniform vec4 uAuxMix;
    uniform vec4 uPetrovaContactA;
    uniform vec4 uPetrovaContactB;
    uniform float uFade;
    varying vec2 vUv;

    const mat3 M3 = mat3(0.00, 0.80, 0.60, -0.80, 0.36, -0.48, -0.60, -0.48, 0.64);

    float noise3(vec3 x) {
      vec3 i = floor(x);
      vec3 f = fract(x);
      f = f * f * (3.0 - 2.0 * f);
      vec2 uv = (i.xy + vec2(37.0, 239.0) * i.z) + f.xy;
      vec2 rg = texture2D(uNoiseTex, (uv + 0.5) * 0.00390625).xy;
      return mix(rg.x, rg.y, f.z);
    }

    /* Fast 2-octave fBm for volumetric domain warping (preserves 5-octave mean) */
    float fbm2(vec3 p) {
      float s = 0.5 * noise3(p);
      p = M3 * p * 2.02;
      return s + 0.25 * noise3(p) + 0.109375;
    }

    vec3 aces(vec3 x) {
      return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), 0.0, 1.0);
    }

    vec3 rotY(vec3 v, float a) {
      float c = cos(a);
      float s = sin(a);
      return vec3(v.x * c + v.z * s, v.y, -v.x * s + v.z * c);
    }
  `;

  const GLSL_BODY_CORE_EXT = `
    float hash13(vec3 p0) {
      vec3 p = fract(p0 * 0.1031);
      p += dot(p, p.zyx + 31.32);
      return fract((p.x + p.y) * p.z);
    }

    /* Fast 3-octave fBm for inner volumetric corona plasma (preserves 5-octave mean) */
    float fbm3_vol(vec3 p) {
      float s = 0.5 * noise3(p);
      p = M3 * p * 2.02;
      s += 0.25 * noise3(p);
      p = M3 * p * 2.02;
      return s + 0.125 * noise3(p) + 0.046875;
    }

    vec3 rotX(vec3 v, float a) {
      float c = cos(a);
      float s = sin(a);
      return vec3(v.x, v.y * c - v.z * s, v.y * s + v.z * c);
    }

    vec3 rotZ(vec3 v, float a) {
      float c = cos(a);
      float s = sin(a);
      return vec3(v.x * c - v.y * s, v.x * s + v.y * c, v.z);
    }

    vec3 hash33(vec3 p) {
      p = fract(p * vec3(0.1031, 0.1030, 0.0973));
      p += dot(p, p.yxz + 33.33);
      return fract((p.xxy + p.yxx) * p.zyx);
    }

    vec2 intersectSphere(vec3 ro, vec3 rd, float r) {
      float b = dot(ro, rd);
      float c = dot(ro, ro) - r * r;
      float d = b * b - c;
      if (d < 0.0) return vec2(-1.0);
      float s = sqrt(d);
      return vec2(-b - s, -b + s);
    }

    vec2 bodySparkCell(vec2 gridPos, float density, float sharpness, float phase) {
      vec2 id = floor(gridPos);
      vec2 f = fract(gridPos) - 0.5;
      vec3 h = hash33(vec3(id, 13.7));
      float sparkOn = step(1.0 - density, h.x);
      vec2 cellShift = (h.yz - 0.5) * 0.68;
      vec2 dVec = f - cellShift;
      float d2 = dot(dVec, dVec);
      float twinkle = 0.52 + 0.48 * sin(phase + h.y * 6.2831853);
      float core = exp(-d2 * sharpness) * sparkOn * twinkle;
      float halo = exp(-d2 * (sharpness * 0.25)) * sparkOn * twinkle * 0.48;
      return vec2(core, halo);
    }

    /* Annular / Total Solar Eclipse & Amber Diamond Ring (awaiting_approval stasis) */
    vec4 evalDiamondEclipse(
      vec2 p,
      float r2d,
      float dPerp,
      float limbAa,
      float detailLod,
      float holdMix,
      float time,
      vec3 vividHue,
      bool isStar
    ) {
      if (holdMix <= 0.002 || r2d > 1.38) return vec4(0.0);
      float hEase = holdMix * holdMix * (3.0 - 2.0 * holdMix);
      float dAng = 0.68 + time * 0.055;
      vec2 dDir = vec2(cos(dAng), sin(dAng));
      vec2 rDir = r2d > 1e-4 ? p / r2d : dDir;
      float cosContact = clamp(dot(rDir, dDir), -1.0, 1.0);
      float angDist = acos(cosContact);

      float rLimb = isStar ? 0.994 : 1.002;
      float innerMask = smoothstep(rLimb - 0.055 - limbAa, rLimb + limbAa * 0.65, dPerp);
      float drLimb = (dPerp - rLimb) / max(0.011, limbAa * 1.35);
      float grazingRing = exp(-drLimb * drLimb * 1.65);

      float hOut = max(0.0, dPerp - rLimb);
      float streamerNoise = fbm2(vec3(rDir * 3.8, time * 0.08));
      float outerCorona =
        exp(-hOut * (isStar ? 5.8 : 7.8)) *
        (0.72 + 0.56 * streamerNoise) *
        innerMask *
        (1.0 - smoothstep(1.22, 1.37, dPerp));

      /* Baily's beads along the grazing lunar/terrain valleys near the contact arc */
      float beadArc = exp(-angDist * angDist * 2.4) * grazingRing;
      float beadWave = 0.5 + 0.5 * cos(angDist * 34.0 - time * 0.45) * cos(angDist * 19.0 + 1.3);
      float bailyBeads = beadArc * smoothstep(0.58, 0.94, beadWave) * (0.35 + 0.65 * detailLod);

      /* HDR Diamond Ring point-spread flare & tangential horizon caustic */
      vec2 dVec = p - dDir * rLimb;
      float d2 = dot(dVec, dVec);
      float diamondCore = exp(-d2 * 210.0);
      float limbCaustic = exp(-angDist * angDist * 7.5) * grazingRing;
      float diamondHalo = exp(-d2 * 24.0) * 0.62 + exp(-d2 * 5.2) * 0.16;
      vec2 dTang = vec2(-dDir.y, dDir.x);
      float alongT = dot(dVec, dTang);
      float alongN = dot(dVec, dDir);
      float streak = exp(-alongT * alongT * 18.0) * exp(-alongN * alongN * 420.0) * 0.85;

      vec3 deepCopper = mix(vec3(0.78, 0.28, 0.04), vividHue * 0.65 + vec3(0.45, 0.20, 0.02), 0.18);
      vec3 moltenAmber = vec3(1.0, 0.66, 0.16);
      vec3 diamondWhite = vec3(1.0, 0.96, 0.84);

      vec3 hdr =
        deepCopper * (outerCorona * 1.15 + diamondHalo * 0.95) +
        moltenAmber * (grazingRing * 1.45 + outerCorona * 0.72 + limbCaustic * 1.65 + bailyBeads * 1.35 + diamondHalo * 1.40 + streak * 1.15) +
        diamondWhite * (diamondCore * 3.85 + limbCaustic * 0.95 + bailyBeads * 0.85 + streak * 0.75);

      float vis = clamp((grazingRing * 0.65 + outerCorona * 0.48 + diamondCore * 0.95 + diamondHalo * 0.55) * hEase, 0.0, 0.96);
      return vec4(hdr * hEase, vis);
    }
  `;

  const GLSL_BODY_VORONOI = `
    /* 3D Voronoi / Worley cellular noise on a centered 2x2x2 lattice (8 cells) returning (F1, F2) */
    vec2 voronoi3D(vec3 x, float t) {
      vec3 n = floor(x);
      vec3 f = fract(x);
      float f1 = 8.0;
      float f2 = 8.0;
      float tCycle = t * 0.15915494;
      for (int k = 0; k <= 1; k++) {
        for (int j = 0; j <= 1; j++) {
          for (int i = 0; i <= 1; i++) {
            vec3 g = vec3(float(i), float(j), float(k));
            vec3 o = hash33(n + g);
            vec3 ph = abs(fract(o + tCycle) * 2.0 - 1.0);
            o = (ph * ph * (3.0 - 2.0 * ph) - 0.5) * 0.45;
            vec3 r = g + o - f;
            float d = dot(r, r);
            if (d < f1) {
              f2 = f1;
              f1 = d;
            } else if (d < f2) {
              f2 = d;
            }
          }
        }
      }
      return vec2(sqrt(f1), sqrt(f2));
    }
  `;

  const GLSL_BODY_RIDGED_FAST = `
    float ridged3_fast(vec3 p) {
      float a = 0.5;
      float s = 0.0;
      float norm = 0.0;
      for (int i = 0; i < 3; i++) {
        float v = noise3(p);
        s += a * (1.0 - abs(v * 2.0 - 1.0));
        norm += a;
        p = M3 * p * 2.04;
        a *= 0.48;
      }
      return s / max(norm, 1e-4);
    }

    /* Oren-Nayar rough microfacet diffuse reflectance for rocky planets and moons */
    float orenNayar(vec3 n, vec3 v, vec3 l, float roughness) {
      float nl = max(dot(n, l), 0.0);
      float nv = max(dot(n, v), 1e-4);
      float s2 = roughness * roughness;
      float A = 1.0 - 0.5 * (s2 / (s2 + 0.33));
      float B = 0.45 * (s2 / (s2 + 0.09));
      vec3 lProj = normalize(l - n * nl + 1e-5);
      vec3 vProj = normalize(v - n * nv + 1e-5);
      float cosPhi = max(dot(lProj, vProj), 0.0);
      float sinAlpha = sqrt(max(0.0, 1.0 - min(nl, nv) * min(nl, nv)));
      float tanBeta = sqrt(max(0.0, 1.0 - max(nl, nv) * max(nl, nv))) / max(max(nl, nv), 1e-3);
      return nl * (A + B * cosPhi * sinAlpha * tanBeta);
    }
  `;

  const GLSL_BODY_PLANET_COMMON = `
    /* Henyey-Greenstein Mie forward-scattering phase function (g in 0.76 .. 0.85) */
    float phaseMie(float cosTheta, float g) {
      float g2 = g * g;
      return (1.0 - g2) / (4.0 * 3.14159265 * pow(max(1.0 + g2 - 2.0 * g * cosTheta, 1e-4), 1.5));
    }

    /* Volumetric Rayleigh + Mie Single-Scattering Atmosphere (adaptive jittered steps, Beer-Lambert) */
    vec4 computeAtmosphere(
      vec3 ro,
      vec3 rd,
      vec3 sunDir,
      vec3 sunCol,
      float planetRadius,
      float atmosRadius,
      vec3 betaR,
      vec3 betaM,
      float scaleR,
      float scaleM,
      float mieG,
      float spin,
      bool isGasGiant,
      float jitter,
      float detailLod
    ) {
      vec2 atmosHit = intersectSphere(ro, rd, atmosRadius);
      if (atmosHit.y < 0.0) return vec4(0.0);

      vec2 planetHit = intersectSphere(ro, rd, planetRadius);
      if (planetHit.x > 0.0 && dot(normalize(ro + rd * planetHit.x), sunDir) < -0.14) {
        return vec4(0.0);
      }
      float tStart = max(0.0, atmosHit.x);
      float tEnd = planetHit.x > 0.0 ? planetHit.x : atmosHit.y;
      float span = max(0.0, tEnd - tStart);
      if (span <= 1e-4) return vec4(0.0);

      int maxAtmoSteps = detailLod > 0.35 ? (planetHit.x > 0.0 ? 4 : 6) : (planetHit.x > 0.0 ? 2 : 4);
      float stepSize = span / float(maxAtmoSteps);
      float t = tStart + jitter * stepSize;

      float opticalDepthR = 0.0;
      float opticalDepthM = 0.0;
      vec3 scatteringR = vec3(0.0);
      vec3 scatteringM = vec3(0.0);

      float cosTheta = dot(rd, sunDir);
      float phaseR = (3.0 / (16.0 * 3.14159265)) * (1.0 + cosTheta * cosTheta);
      float phaseM = phaseMie(cosTheta, mieG) + 0.24 * phaseMie(abs(cosTheta), 0.52);
      float invAtmosSpan = 1.0 / max(atmosRadius - planetRadius, 1e-3);

      for (int i = 0; i < 6; i++) {
        if (i >= maxAtmoSteps) break;
        vec3 samplePos = ro + rd * t;
        float r = length(samplePos);
        float altitude = max(0.0, r - planetRadius);
        float normAlt = clamp(altitude * invAtmosSpan, 0.0, 1.0);
        /* Smooth exospheric window so density reaches exact zero at atmosRadius (no hard shell edge) */
        float omAlt = 1.0 - normAlt;
        float exoFade = omAlt * omAlt;

        float dR = exp(-normAlt * scaleR) * exoFade * stepSize;
        float dM = exp(-normAlt * scaleM) * exoFade * stepSize;

        if (isGasGiant) {
          float lowAltMask = 1.0 - smoothstep(0.0, 0.35, normAlt);
          float bandMod = 1.0 + 0.12 * lowAltMask * sin(samplePos.y * 8.5);
          dM *= bandMod;
        }

        opticalDepthR += dR;
        opticalDepthM += dM;

        float sunLimbCos = dot(samplePos / max(r, 1e-4), sunDir);
        float sunLightFactor = smoothstep(-0.08, 0.32, sunLimbCos);

        vec3 tau = betaR * opticalDepthR + betaM * 1.15 * opticalDepthM;
        vec3 attenuation = exp(-tau);

        scatteringR += attenuation * dR * sunLightFactor;
        scatteringM += attenuation * dM * sunLightFactor;

        t += stepSize;
      }

      vec3 totalInscatter = (scatteringR * betaR * phaseR + scatteringM * betaM * phaseM) * sunCol;
      float scatterLuma = max(totalInscatter.r, max(totalInscatter.g, totalInscatter.b));
      float optAlpha = 1.0 - exp(-(opticalDepthR * 2.0 + opticalDepthM * 3.2));
      float opacity = clamp(optAlpha * smoothstep(0.0, 0.18, scatterLuma), 0.0, 0.92);
      return vec4(totalInscatter, opacity);
    }

    /* Thermal surface backlighting & relief shadows cast by the Petrova plasma impact onto a planet */
    vec3 evalPetrovaSurfaceLight(
      vec3 N,
      vec3 V,
      vec3 nPertLocal,
      vec3 nLocal,
      vec3 vLocal,
      vec3 cu,
      vec3 cv,
      vec3 cw,
      float eqPitch,
      float tiltZ,
      float spin,
      float ocean,
      float cloudWisp,
      vec3 baseAlbedo,
      vec4 pCon
    ) {
      if (pCon.w <= 0.002 || pCon.z < 0.75) return vec3(0.0);
      vec2 cDir = normalize(pCon.xy + vec2(1e-5, 0.0));
      vec3 pDir3 = normalize(cu * cDir.x + cv * cDir.y - cw * 0.34);
      vec3 pLocal = rotY(rotX(rotZ(pDir3, -tiltZ), -eqPitch), -spin);
      float ndotp = dot(N, pDir3);
      float ndotv = max(dot(N, V), 0.0);
      float pWrap = smoothstep(-0.28, 0.80, ndotp);
      if (pWrap <= 0.001) return vec3(0.0);

      float pRelief = clamp(dot(nPertLocal, pLocal), 0.0, 1.0);
      float luma = dot(baseAlbedo, vec3(0.299, 0.587, 0.114));
      vec3 thermalAlbedo = mix(vec3(0.38, 0.10, 0.04), vec3(1.0, 0.70, 0.28), clamp(luma * 1.75, 0.0, 1.0));
      vec3 litAlbedo = mix(baseAlbedo, thermalAlbedo, smoothstep(-0.18, 0.62, ndotp) * 0.86);

      float diffP = pWrap * mix(
        0.14 + 0.86 * pRelief,
        smoothstep(-0.08, 0.84, ndotp),
        ocean * (1.0 - cloudWisp * 0.7)
      );
      vec3 hP = normalize(pLocal + vLocal);
      float specP = pow(max(dot(mix(nPertLocal, nLocal, 0.55), hP), 0.0), 18.0) *
        mix(0.26, 0.96, ocean) * max(ndotp, 0.0);

      vec3 pSunCol = mix(
        vec3(0.96, 0.14, 0.03),
        mix(vec3(1.0, 0.44, 0.06), vec3(1.0, 0.88, 0.44), smoothstep(0.22, 0.86, ndotp)),
        smoothstep(-0.22, 0.44, ndotp)
      );
      /* Smooth handoff near the grazing limb so evalPetrovaPlanetSplash bridges r2d=1.014 with zero step */
      float limbHandoff = smoothstep(0.0, 0.24, ndotv);

      return (litAlbedo * (2.35 * diffP) * pSunCol + vec3(1.0, 0.90, 0.50) * (specP * 0.95)) * limbHandoff * pCon.w;
    }

    /* Spherical magnetospheric bow-shock splash & scattered astrophage debris hugging the planet's curvature */
    vec3 evalPetrovaPlanetSplash(vec2 p, float r2d, vec4 pCon, float time) {
      if (pCon.w <= 0.002 || pCon.z < 0.75 || r2d > 1.38) return vec3(0.0);
      vec2 cDir = normalize(pCon.xy + vec2(1e-5, 0.0));
      vec2 cPerp = vec2(-cDir.y, cDir.x);
      vec2 rUnit = r2d > 1e-4 ? p / r2d : cDir;
      float cosAng = dot(rUnit, cDir);
      float sinAng = dot(rUnit, cPerp);
      float ang = atan(abs(sinAng), cosAng);
      float wideWindow = 1.0 - smoothstep(0.18, 1.26, ang);
      wideWindow *= wideWindow;
      if (wideWindow <= 0.0005) return vec3(0.0);

      /* Center the liquid plasma crescent right on the optical limb (r2d=1.005) so it hugs the sphere tightly */
      float rBow = 1.005 + 0.012 * ang * ang;
      float turb = fbm3_vol(vec3(ang * 4.2 - time * 1.55, (r2d - rBow) * 8.5, sinAng * 2.8 + time * 0.35));
      float dr = r2d - rBow;
      float sigmaIn = mix(0.118, 0.026, smoothstep(0.0, 1.18, ang));
      float sigmaOut = mix(0.125, 0.022, smoothstep(0.0, 1.18, ang));
      float sigmaR = dr < 0.0 ? sigmaIn : sigmaOut;
      float dNorm = dr / max(sigmaR, 0.015);
      float radialCutoff = 1.0 - smoothstep(1.14, 1.36, r2d);
      radialCutoff *= radialCutoff;
      float crescentWindow = exp(-ang * ang * 1.85) * wideWindow * radialCutoff;
      float sheathWindow = wideWindow * radialCutoff;

      float shockCore = exp(-dNorm * dNorm * 3.1) * crescentWindow * (1.18 + 0.58 * turb);
      float shockSheath = exp(-dNorm * dNorm * 1.25) * sheathWindow * (0.90 + 0.48 * turb);

      /* Single focal stagnation hotspot where the concentrated Petrova core slams into the spherical shield */
      float focalImpact = exp(-ang * ang * 11.5) * exp(-dNorm * dNorm * 2.4) * radialCutoff * 1.28;

      /* Scattered incandescent astrophage micro-particles around the impact hemisphere */
      vec2 sparkCoord = vec2((r2d - 0.94) * 3.4 - time * 0.46, sinAng * 2.5);
      vec2 spFine = bodySparkCell(sparkCoord * 6.5 + vec2(11.3, 4.7), 0.70, 16.0, time * 3.8);
      vec2 spHero = bodySparkCell(sparkCoord * 3.6 + vec2(23.1, -9.2), 0.52, 19.0, time * 4.9);
      float cloudEnv = exp(-max(0.0, 0.88 - r2d) * 20.0) * exp(-max(0.0, r2d - 1.01) * 8.5) * sheathWindow;
      float spCore = (spFine.x * 1.18 + spHero.x * 1.90) * cloudEnv;
      float spHalo = (spFine.y * 0.96 + spHero.y * 1.48) * cloudEnv;

      vec3 deepRuby = vec3(0.55, 0.012, 0.020);
      vec3 petrovaCrimson = vec3(0.98, 0.045, 0.032);
      vec3 scarletCore = vec3(1.0, 0.34, 0.05);
      vec3 incandescentGold = vec3(1.0, 0.92, 0.52);

      float hotSplash = shockCore + focalImpact;
      float hotSplashPeak = hotSplash * sqrt(max(hotSplash, 0.0));
      float spPeak = spCore * sqrt(max(spCore, 0.0));

      vec3 splashRad =
        deepRuby * (shockSheath * 1.18 + spHalo * 1.12) +
        petrovaCrimson * (shockSheath * 1.28 + hotSplash * 0.78 + spHalo * 1.48 + spCore * 0.88) +
        scarletCore * (hotSplash * 1.38 + shockSheath * 0.58 + spCore * 1.62) +
        incandescentGold * (hotSplashPeak * 1.70 + spPeak * 1.38);

      return splashRad * pCon.w;
    }

    /* Exospheric Vocal & Active Airglow modulated by presence carrier, tool swells, and message.delta beats */
    vec4 evalVocalAirglow(
      float dPerp,
      vec3 vividHue,
      vec3 sunSpectral,
      float airglowMix,
      float time
    ) {
      if (airglowMix <= 0.002) return vec4(0.0);
      float hExo = max(0.0, dPerp - 0.985);
      float wave = 0.64 + 0.36 * sin(hExo * 26.0 - time * 4.2);
      float exoShell = exp(-hExo * 9.0) * smoothstep(0.84, 1.00, dPerp) * (1.0 - smoothstep(1.18, 1.32, dPerp));
      vec3 glowCol = mix(vividHue, mix(vec3(1.0), sunSpectral, 0.35), 0.28);
      vec3 hdr = glowCol * exoShell * wave * airglowMix * 1.38;
      return vec4(hdr, clamp(exoShell * airglowMix * 0.52, 0.0, 0.74));
    }

    /* Nocturnal Bioluminescence & Iridescent Noctilucent Mesospheric Clouds (dreamMix) */
    vec3 evalNoctilucentDream(
      vec3 q,
      float ndotl,
      float ndotv,
      vec3 vividHue,
      float dreamMix,
      float time
    ) {
      if (dreamMix <= 0.002) return vec3(0.0);
      float nightEnv = smoothstep(0.26, -0.20, ndotl);
      if (nightEnv <= 0.001) return vec3(0.0);
      vec3 qDream = rotY(q, time * 0.022) * 2.6;
      float wispA = fbm3_vol(qDream + vec3(0.0, time * 0.018, 2.1));
      float wispB = fbm2(qDream * 1.85 - vec3(time * 0.015, 1.4, 0.0));
      float ribbon = smoothstep(0.44, 0.80, wispA * 0.65 + wispB * 0.35);
      vec3 dreamCol = mix(mix(vividHue, vec3(0.32, 0.72, 1.0), 0.45), vec3(0.68, 0.48, 0.98), wispB);
      float omV = max(1.0 - ndotv, 0.0);
      float nightLimb = omV * omV * sqrt(omV) * (0.35 + 0.65 * ribbon);
      return dreamCol * (ribbon * 0.36 + nightLimb * 0.44) * nightEnv * dreamMix;
    }

    /* Dark Copper-Crimson Geomagnetic & Ionospheric Storm (errorMix) */
    vec4 evalGeomagneticStorm(
      vec3 q,
      float dPerp,
      float detailLod,
      float errorMix,
      float time
    ) {
      if (errorMix <= 0.002) return vec4(0.0);
      float pulse = 0.78 + 0.22 * sin(time * 2.1);
      float rift = ridged3_fast(q * 3.2 + vec3(time * 0.05, -time * 0.04, 1.7));
      float rift2 = rift * rift;
      float shear = rift2 * rift * smoothstep(0.45, 0.86, rift);
      float limbCorona = exp(-max(0.0, dPerp - 0.99) * 10.5) * smoothstep(0.86, 1.005, dPerp) * (1.0 - smoothstep(1.16, 1.30, dPerp));
      vec3 darkCrimson = vec3(0.76, 0.09, 0.03);
      vec3 moltenCopper = vec3(1.0, 0.38, 0.08);
      vec3 hdr = (darkCrimson * (shear * 0.65 + limbCorona * 0.95) + moltenCopper * shear * mix(0.45, 0.95, detailLod)) * errorMix * pulse;
      return vec4(hdr, clamp(limbCorona * errorMix * 0.55, 0.0, 0.75));
    }

    void evalPlanetBasis(
      vec2 p,
      out vec3 cw,
      out vec3 cu,
      out vec3 cv,
      out vec3 ro,
      out vec3 rd,
      out vec3 vividPlanetHue,
      out vec3 L_atmo,
      out vec3 sunSpectral,
      out float b,
      out float disc,
      out float dPerp,
      out float limbAa,
      out float detailLod,
      out float spin,
      out float eqPitch,
      out float tiltZ,
      out float airglowMix,
      out float holdMix,
      out float holdLightMix,
      out float queuedMix,
      out float dreamMix,
      out float errorMix
    ) {
      float activeMix = clamp(uStateMix.x, 0.0, 1.0);
      float toolPulse = clamp(uStateMix.y, 0.0, 1.0);
      float speakGlow = clamp(uStateMix.z, 0.0, 1.0);
      holdMix = clamp(uStateMix.w, 0.0, 1.0);
      airglowMix = clamp(
        max(speakGlow, activeMix * 0.62 + max(toolPulse * 0.38, speakGlow * 0.42)),
        0.0,
        1.0
      );
      queuedMix = clamp(uAuxMix.x, 0.0, 1.0);
      dreamMix = clamp(uAuxMix.y, 0.0, 1.0);
      errorMix = clamp(uAuxMix.z, 0.0, 1.0);

      cw = normalize(uViewDir);
      cu = normalize(uCamRight - cw * dot(uCamRight, cw));
      cv = normalize(uCamUp - cw * dot(uCamUp, cw));
      float spinPhase = uSpinPhase > 0.0 ? uSpinPhase : uTime;

      ro = -cw * 6.0;
      rd = normalize(cw * 6.0 + cu * p.x + cv * p.y);

      float cMaxP = max(uColour.r, max(uColour.g, uColour.b));
      float cMinP = min(uColour.r, min(uColour.g, uColour.b));
      vividPlanetHue = clamp((uColour - cMinP * 0.65) / max(cMaxP - cMinP * 0.65, 1e-4), 0.0, 1.0);

      vec3 L_base = length(uSunDir) > 1e-3 ? normalize(uSunDir) : normalize(vec3(-0.64, 0.48, 0.60));
      float diamondAng = 0.68 + uTime * 0.055;
      vec3 L_eclipse = normalize(cw * 0.90 + (cu * cos(diamondAng) + cv * sin(diamondAng)) * 0.43);
      holdLightMix = holdMix * holdMix * (3.0 - 2.0 * holdMix);
      L_atmo = normalize(mix(L_base, L_eclipse, holdLightMix));

      vec3 baseSunSpectral = mix(uInk, uSunColour, 0.58) * max(uEclipse, 0.12) * (1.0 - 0.25 * errorMix);
      sunSpectral = mix(baseSunSpectral, vec3(1.0, 0.72, 0.26) * 1.18, holdLightMix * 0.76);

      b = dot(ro, rd);
      float c = dot(ro, ro) - 1.0;
      disc = b * b - c;
      dPerp = sqrt(max(0.0, dot(ro, ro) - b * b));
      limbAa = max(length(vec2(dFdx(dPerp), dFdy(dPerp))), max(fwidth(dPerp) * 0.7071, 0.003));
      detailLod = 1.0 - smoothstep(0.012, 0.042, limbAa);

      spin = spinPhase * (0.044 + uEnergy * 0.034);
      eqPitch = 0.26;
      tiltZ = uTilt != 0.0 ? uTilt : -0.32;
    }

    vec3 applyPlanetSurfaceStatesAndAtmo(
      vec3 sphereCol,
      vec3 N,
      vec3 V,
      vec3 q,
      float ndotl,
      float ndotv,
      float fresnel,
      float daySide,
      float atmoRimWeight,
      float ringShadow,
      float dPerp,
      float detailLod,
      vec3 vividPlanetHue,
      vec3 sunSpectral,
      vec4 atmo,
      float airglowMix,
      float holdLightMix,
      float queuedMix,
      float dreamMix,
      float errorMix,
      float diskHazeWeight,
      float diskAttenWeight
    ) {
      if (holdLightMix > 0.002) {
        sphereCol += mix(uDeep, vividPlanetHue, 0.35) * (0.011 + 0.016 * fresnel) * holdLightMix;
      }
      if (queuedMix > 0.002) {
        float dawnTerm = exp(-((ndotl + 0.05) * (ndotl + 0.05)) * 28.0);
        vec3 dawnTint = mix(uInk, vividPlanetHue, 0.42);
        sphereCol += dawnTint * (dawnTerm * 0.26 + fresnel * smoothstep(-0.28, 0.20, ndotl) * 0.22) * queuedMix;
      }
      sphereCol += evalNoctilucentDream(q, ndotl, ndotv, vividPlanetHue, dreamMix, uTime);
      if (errorMix > 0.002) {
        vec4 surfStorm = evalGeomagneticStorm(q, dPerp, detailLod, errorMix, uTime);
        sphereCol = sphereCol * (1.0 - 0.18 * errorMix) + surfStorm.rgb;
      }

      vec3 atmosphereColor = mix(vividPlanetHue, mix(vec3(1.0), sunSpectral, 0.25), 0.22);
      float subSolarLimb = pow(max(1.0 - ndotv, 1e-4), 4.2) * pow(clamp(ndotl + 0.12, 1e-4, 1.0), 1.2);
      float rimStateBoost = 1.0 + 0.46 * airglowMix;
      vec3 atmosphere = (atmosphereColor * fresnel * daySide * atmoRimWeight * rimStateBoost +
        mix(atmosphereColor, vec3(1.0, 0.95, 0.82), 0.45) * subSolarLimb * 1.45) * ringShadow;
      float atmoDayMask = smoothstep(-0.14, 0.34, ndotl);
      return sphereCol * (1.0 - atmo.a * atmoDayMask * diskAttenWeight) +
        atmo.rgb * atmoDayMask * diskHazeWeight +
        atmosphere * max(uEclipse, 0.12);
    }

    vec4 finalizePlanetNoRing(
      vec2 p,
      float r2d,
      float dPerp,
      float limbAa,
      float detailLod,
      bool hitSphere,
      vec3 sphereCol,
      float sphereAlpha,
      vec4 atmo,
      vec4 stormState,
      vec3 vividPlanetHue,
      vec3 sunSpectral,
      float airglowMix,
      float holdMix
    ) {
      float atmoEdgeMask = 1.0 - smoothstep(1.38, 1.54, r2d);
      vec3 petrovaSplashHdr =
        (evalPetrovaPlanetSplash(p, r2d, uPetrovaContactA, uTime) +
         evalPetrovaPlanetSplash(p, r2d, uPetrovaContactB, uTime + 3.7)) *
        atmoEdgeMask;

      vec4 vocalGlow = evalVocalAirglow(dPerp, vividPlanetHue, sunSpectral, airglowMix, uTime);
      vec4 eclipseDiamond = evalDiamondEclipse(
        p, r2d, dPerp, limbAa, detailLod, holdMix, uTime, vividPlanetHue, false
      );
      vec3 stateExoHdr =
        (vocalGlow.rgb + eclipseDiamond.rgb + stormState.rgb * 0.72) * atmoEdgeMask;
      float stateExoAlpha =
        clamp(max(max(vocalGlow.a, eclipseDiamond.a), stormState.a), 0.0, 0.95) * atmoEdgeMask;

      vec3 atmoHalo = atmo.rgb * 1.35 * atmoEdgeMask;
      vec3 col = vec3(0.0);
      float alpha = 0.0;
      if (hitSphere) {
        vec3 exoBg = atmoHalo + stormState.rgb * 0.72 * atmoEdgeMask;
        vec3 diskCol = mix(exoBg, sphereCol, sphereAlpha);
        diskCol += petrovaSplashHdr * 1.32 + (vocalGlow.rgb * mix(1.0, 0.52, sphereAlpha) + eclipseDiamond.rgb) * atmoEdgeMask;
        vec3 diskTone = aces(diskCol * 0.96);
        float diskLuma = max(diskTone.r, max(diskTone.g, diskTone.b));
        float haloAlpha = clamp(max(diskLuma * 0.95, stateExoAlpha), 0.0, 0.95);
        alpha = mix(haloAlpha, 1.0, sphereAlpha);
        col = alpha > 1e-3 ? diskTone / max(alpha, 1e-3) : vec3(0.0);
      } else {
        vec3 haloHdr = atmoHalo + petrovaSplashHdr * 1.32 + stateExoHdr;
        vec3 haloTone = aces(haloHdr * 0.96);
        float haloLuma = max(haloTone.r, max(haloTone.g, haloTone.b));
        alpha = clamp(max(haloLuma * 0.95, stateExoAlpha), 0.0, 0.95);
        col = alpha > 1e-3 ? haloTone / alpha : vec3(0.0);
      }
      return vec4(col, alpha);
    }
  `;

  const BODY_STAR_FRAGMENT = `${GLSL_BODY_UNIFORMS}${GLSL_BODY_CORE_EXT}${GLSL_BODY_VORONOI}
    /* Blackbody spectral HDR mapping (2200 K .. 9000 K) infused with agent persona hue */
    vec3 evalBlackbody(float tempK, vec3 c0, vec3 c1, vec3 c2, vec3 c3) {
      float u = clamp((tempK - 2100.0) * 0.0001785714, 0.0, 1.35);
      return u < 0.42
        ? mix(c0, c1, smoothstep(0.0, 0.42, u))
        : u < 0.88
          ? mix(c1, c2, smoothstep(0.42, 0.88, u))
          : mix(c2, c3, clamp((u - 0.88) * 2.12766, 0.0, 1.0));
    }

    void main() {
      vec2 p = (vUv * 2.0 - 1.0) * 1.6;
      float r2d = length(p);
      if (r2d > 1.58) discard;

      float activeMix = clamp(uStateMix.x, 0.0, 1.0);
      float toolPulse = clamp(uStateMix.y, 0.0, 1.0);
      float speakGlow = clamp(uStateMix.z, 0.0, 1.0);
      float holdMix = clamp(uStateMix.w, 0.0, 1.0);
      float airglowMix = clamp(
        max(speakGlow, activeMix * 0.62 + max(toolPulse * 0.38, speakGlow * 0.42)),
        0.0,
        1.0
      );
      float queuedMix = clamp(uAuxMix.x, 0.0, 1.0);
      float dreamMix = clamp(uAuxMix.y, 0.0, 1.0);
      float errorMix = clamp(uAuxMix.z, 0.0, 1.0);

      vec3 cw = normalize(uViewDir);
      vec3 cu = normalize(uCamRight - cw * dot(uCamRight, cw));
      vec3 cv = normalize(uCamUp - cw * dot(uCamUp, cw));
      float spinPhase = uSpinPhase > 0.0 ? uSpinPhase : uTime;

      /* Helios Procedural Star: Photosphere (3D Voronoi granulation + Eddington limb darkening)
       * + Chromosphere & Volumetric Corona (3/7 steps + magnetic dipole loops + HDR bloom)
       * + Petrova Ignition & Astrophysical Presence States (Total Solar Eclipse, Coronal Breath, Slumber) */
      vec3 ro = -cw * 4.2;
      vec3 rd = normalize(cw * 4.2 + (cu * p.x + cv * p.y) * 1.72);
      float pSunMix = clamp(max(uPetrovaContactA.w, uPetrovaContactB.w), 0.0, 1.0);
      float pSunEase = pSunMix * pSunMix * (3.0 - 2.0 * pSunMix);
      float holdSunEase = holdMix * holdMix * (3.0 - 2.0 * holdMix);
      vec2 cSunDirA = uPetrovaContactA.w > 0.002 ? normalize(uPetrovaContactA.xy + vec2(1e-5, 0.0)) : vec2(1.0, 0.0);
      vec2 cSunDirB = uPetrovaContactB.w > 0.002 ? normalize(uPetrovaContactB.xy + vec2(1e-5, 0.0)) : -cSunDirA;

      float cMax = max(uColour.r, max(uColour.g, uColour.b));
      float cMin = min(uColour.r, min(uColour.g, uColour.b));
      vec3 baseHue = clamp((uColour - cMin * 0.82) / max(cMax - cMin * 0.82, 1e-4), 0.0, 1.0);
      vec3 base2 = baseHue * baseHue;
      vec3 baseSqrt = sqrt(baseHue);
      vec3 bbC0 = base2 * mix(vec3(1.0), baseSqrt, 0.80) * 0.24;
      vec3 bbC1 = baseHue * baseSqrt * mix(vec3(1.0), baseSqrt, 0.50) * 1.15;
      vec3 bbC2 = baseHue * mix(vec3(1.0), baseSqrt, 0.50) * 2.10;
      vec3 bbC3 = mix(baseHue, vec3(1.0), 0.35) * 3.50;

      float bClose = dot(ro, rd);
      float dPerp = sqrt(max(0.0, dot(ro, ro) - bClose * bClose));
      float sunLimbAa = max(length(vec2(dFdx(dPerp), dFdy(dPerp))), max(fwidth(dPerp) * 0.7071, 0.0035));
      float detailLod = 1.0 - smoothstep(0.012, 0.045, sunLimbAa);
      float diskCoverage = 1.0 - smoothstep(1.0 - sunLimbAa * 0.95, 1.0 + sunLimbAa * 0.45, dPerp);
      vec2 hit = intersectSphere(ro, rd, 1.0);
      vec3 color = vec3(0.0);

      /* 1. Photosphere surface (r <= 1.0 R_sun, analytically anti-aliased across 1 screen pixel) */
      if (dPerp < 1.0 + sunLimbAa * 0.45) {
        float tDisk = hit.x > 0.0 ? hit.x : max(0.0, -bClose);
        vec3 sp = ro + rd * tDisk;
        vec3 n = normalize(sp);
        float mu = max(0.0, dot(n, -rd));
        float muSqrt = sqrt(mu);

        /* Eddington centre-to-limb darkening with deep persona-hue horizon shift */
        float limb = 0.22 + 0.78 * (muSqrt * mix(1.0, muSqrt, 0.16));
        vec3 limbExp = mix(vec3(0.98), vec3(0.24), baseHue);
        vec3 limbSpec = vec3(pow(max(mu, 1e-4), limbExp.r), pow(max(mu, 1e-4), limbExp.g), pow(max(mu, 1e-4), limbExp.b));

        /* Solar differential rotation integrated via continuous spinPhase */
        vec3 nSolar = rotZ(n, -0.16);
        float sin2Lat = nSolar.y * nSolar.y;
        float baseSpin = spinPhase * (0.046 + uEnergy * 0.028);
        float latShear = (0.28 * sin(uTime * 0.065) + 0.12 * sin(uTime * 0.13)) * sin2Lat;
        vec3 nRot = rotY(nSolar, -baseSpin + latShear);

        /* 3D Voronoi convective granulation + hardware LUT micro-granulation */
        vec3 wCoord = nRot * 3.2;
        vec3 warp = vec3(
          fbm2(wCoord + vec3(uTime * 0.06, 0.0, 0.0)),
          fbm2(wCoord + vec3(0.0, uTime * 0.06, 4.7)),
          fbm2(wCoord + vec3(0.0, 0.0, -uTime * 0.06 + 9.2))
        ) - 0.5;
        vec2 cellMacro = voronoi3D(nRot * 6.8 + warp * 0.85, uTime * 0.52);
        float laneMacro = smoothstep(0.025, 0.36, cellMacro.y - cellMacro.x) * (1.0 - 0.38 * cellMacro.x);
        vec3 qMicro = nRot * 12.5 + warp * 1.25 + vec3(0.0, uTime * 0.11, -uTime * 0.09);
        float m1 = 1.0 - abs(noise3(qMicro) * 2.0 - 1.0);
        float m2 = 1.0 - abs(noise3(M3 * qMicro * 2.02) * 2.0 - 1.0);
        float laneMicro = smoothstep(0.20, 0.85, m1 * 0.62 + m2 * 0.38);
        float granulation = clamp(laneMacro * mix(0.88, 0.66, detailLod) + laneMicro * 0.34 * detailLod, 0.0, 1.0);

        /* Magnetic active regions: dark molten sunspots & bright flare filaments (faculae) */
        vec3 nMag = rotY(nSolar, -baseSpin + (0.44 * sin(uTime * 0.048) + 0.20 * sin(uTime * 0.11)) * sin2Lat);
        float mag = fbm3_vol(nMag * 4.2 + warp * 0.92);
        float sunspot = smoothstep(0.60, 0.75, mag) * smoothstep(0.68, 0.08, abs(nRot.y));
        sunspot = clamp(sunspot + 0.38 * errorMix * smoothstep(0.45, 0.68, mag), 0.0, 0.96);
        float fRidge = clamp(1.0 - abs(mag * 2.0 - 1.0), 0.0, 1.0);
        float faculae = (fRidge * fRidge * fRidge) * (1.35 - 0.45 * mu);

        float mu135 = mu * mix(1.0, muSqrt, 0.70);
        float tempK =
          mix(3450.0, 6650.0, granulation) -
          sunspot * 1350.0 +
          faculae * 2650.0 +
          mu135 * 1450.0 -
          dreamMix * 560.0 -
          errorMix * 420.0;
        vec3 photo = evalBlackbody(tempK, bbC0, bbC1, bbC2, bbC3) * limb * limbSpec;
        if (errorMix > 0.002) {
          photo = mix(photo, photo * vec3(1.18, 0.48, 0.28) + vec3(0.42, 0.06, 0.02) * faculae, errorMix * 0.72);
        }

        /* Chromospheric incandescent rim along the grazing horizon */
        float omMu = 1.0 - mu;
        float omMu2 = omMu * omMu;
        float rim = omMu2 * omMu;
        photo += evalBlackbody(8200.0, bbC0, bbC1, bbC2, bbC3) * rim * (0.72 + 0.95 * faculae + 0.45 * queuedMix + 0.62 * airglowMix);

        if (pSunMix > 0.002) {
          /* Petrova thermal shift: deep molten ruby-crimson lanes, fiery scarlet granules & blazing golden-white chromospheric ring */
          float pCell = smoothstep(0.18, 0.88, granulation) * (1.0 - 0.78 * sunspot);
          vec3 pPhoto = mix(
            vec3(0.12, 0.004, 0.005),
            mix(vec3(0.76, 0.022, 0.010), vec3(1.0, 0.28, 0.025), pCell),
            smoothstep(0.06, 0.82, granulation * (1.0 - 0.65 * sunspot))
          );
          float pCell3 = pCell * pCell * pCell;
          pPhoto += vec3(1.0, 0.72, 0.22) * (faculae * 0.45 + pCell3 * 0.32);

          /* Blazing golden-white chromospheric ring around the circumference of Helios */
          float pRim = omMu2 * omMu;
          vec3 pRimCol = mix(vec3(1.0, 0.30, 0.03), vec3(1.0, 0.94, 0.54), omMu * sqrt(omMu));
          pPhoto = pPhoto * (0.48 + 0.52 * limb) + pRimCol * pRim * (2.65 + 0.85 * faculae) * pSunEase;
          photo = mix(photo, pPhoto, pSunEase * 0.95);
        }

        /* Total Solar Eclipse lunar occultation disc during awaiting_approval (holdSunEase) */
        float occLimb = smoothstep(0.988 - sunLimbAa * 1.15, 0.988 + sunLimbAa * 0.85, dPerp);
        photo *= mix(1.0, occLimb * 0.14 + 0.003, holdSunEase);

        color = photo * mix(1.22, 0.92, pSunEase) * mix(0.76, 1.0, clamp(uEclipse, 0.25, 1.0)) * diskCoverage;
      }

      /* 2. Chromosphere & Volumetric Solar Corona (1.0 < r <= 2.28 R_sun, 3/7 steps) */
      float coronaCalm = clamp(uEclipse + 0.32 * airglowMix + 0.35 * holdSunEase, 0.35, 1.0);
      float coronaOuter = mix(1.42, 2.28, coronaCalm);
      vec2 coronaHit = intersectSphere(ro, rd, coronaOuter);
      float coronaVis = 0.0;
      if (coronaHit.y > 0.0) {
        float tStart = max(0.0, coronaHit.x);
        float tEnd = hit.x > 0.0 ? min(coronaHit.y, hit.x) : coronaHit.y;
        float span = max(0.0, tEnd - tStart);
        bool onDisk = hit.x > 0.0;
        int maxSteps = detailLod > 0.35 ? (onDisk ? 3 : 7) : (onDisk ? 2 : 5);
        float invSteps = 1.0 / float(maxSteps);

        float baseCSpin = spinPhase * 0.044;
        float pitchSpin = uTime * 0.028;
        vec3 roC = rotY(rotX(ro, pitchSpin), -baseCSpin);
        vec3 rdC = rotY(rotX(rd, pitchSpin), -baseCSpin);
        vec3 warpT0 = vec3(0.0, uTime * 0.14, 0.0);
        vec3 warpT1 = vec3(3.7, -uTime * 0.125, 1.9);
        float wavePhase = uTime * 0.78;
        float radialFlow = uTime * 0.21;
        float screenLimbAngle = atan(p.y, p.x) - baseCSpin * 0.35;

        for (int i = 0; i < 7; i++) {
          if (i >= maxSteps) break;
          float fi = float(i);
          float t;
          float stepSize;
          if (onDisk) {
            float u0 = fi * invSteps;
            float u1 = (fi + 1.0) * invSteps;
            float uMid = (fi + 0.5) * invSteps;
            t = tEnd - span * (uMid * uMid);
            stepSize = span * (u1 * u1 - u0 * u0);
          } else {
            stepSize = span * invSteps;
            t = tStart + (fi + 0.5) * stepSize;
          }

          vec3 pos = ro + rd * t;
          float dist = length(pos);
          if (dist > 1.0 && dist < coronaOuter) {
            vec3 dirN = pos / dist;
            float viewZ = dot(dirN, cw);
            float h = dist - 1.0;
            vec3 cPos = roC + rdC * t;
            cPos.xy += vec2(-cPos.y, cPos.x) * (h * 0.24);
            vec3 cDir = cPos / dist;
            vec3 q = cPos * 1.75;

            vec2 cw2 = vec2(
              fbm2(q + warpT0),
              fbm2(q + warpT1)
            ) - 0.5;
            vec3 curlWarp = vec3(cw2, (cw2.x - cw2.y) * 0.7);
            float turb = fbm3_vol(cDir * (12.4 - h * 1.85) + curlWarp * 1.65 + vec3(0.0, -radialFlow * 0.65, radialFlow * 0.45));

            float streamer = smoothstep(0.28, 0.82, turb);
            float loopWave = 0.5 + 0.5 * sin(dist * 9.5 - wavePhase + (curlWarp.x + curlWarp.y + curlWarp.z) * 4.2);
            float lw2 = loopWave * loopWave;
            float dipoleArch = lw2 * sqrt(loopWave) * (0.68 + 0.32 * streamer) * exp(-h * 3.1);
            float ridgeA = 1.0 - abs(turb * 2.0 - 1.0);
            float ridgeB = 1.0 - abs((curlWarp.x - curlWarp.y + curlWarp.z) * 2.2);
            float rb = clamp(ridgeA * ridgeB, 0.0, 1.0);
            float promFilament = (rb * rb * sqrt(rb)) * smoothstep(0.30, 0.74, turb) * exp(-h * 2.15);
            /* Sculpted solar prominence plasma loops (macroscopic coronal arches) */
            float limbAngle = screenLimbAngle + h * 0.24;
            float archWaveA = sin(limbAngle * 5.0 + viewZ * 2.2 + (curlWarp.x - curlWarp.y) * 3.4);
            float archWaveB = cos(limbAngle * 8.0 - viewZ * 2.8 + (curlWarp.y + curlWarp.z) * 3.8);
            float archCrestA = 0.14 + 0.24 * max(0.0, archWaveA);
            float archCrestB = 0.10 + 0.18 * max(0.0, archWaveB);
            float da = (h - archCrestA) * 14.7059;
            float db = (h - archCrestB) * 18.1818;
            float archTubeA = exp(-da * da) * smoothstep(0.02, 0.08, h);
            float archTubeB = exp(-db * db) * smoothstep(0.015, 0.06, h);
            float al = clamp(1.0 - abs(archWaveA), 0.0, 1.0);
            float archLegs = exp(-h * 3.4) * (al * al);
            float archNoise = clamp(turb * 0.68 + (0.5 + 0.5 * max(archWaveA, archWaveB)) * 0.32, 0.0, 1.0);
            float promArch = (archNoise * archNoise * archNoise) * (archTubeA * 3.45 + archTubeB * 2.60 + archLegs * 2.35) * smoothstep(0.94, 0.14, abs(viewZ));
            float chromoShell = exp(-h * 10.5);
            float vocalBreath = 1.0 + 0.52 * airglowMix * (0.55 + 0.45 * sin(h * 14.0 - uTime * 4.0));
            float coronaShell = exp(-h * mix(4.0, 2.35, coronaCalm)) * smoothstep(coronaOuter, 1.05, dist) * vocalBreath;

            float rho = chromoShell * (0.85 + 1.65 * dipoleArch + 1.05 * streamer + 1.45 * promFilament + 1.95 * promArch) +
                        coronaShell * (0.28 + 1.28 * streamer + 1.05 * dipoleArch + 1.55 * promFilament + 2.45 * promArch);
            float cTemp = mix(3200.0, 8100.0, clamp(chromoShell * 0.62 + dipoleArch * 0.85 + streamer * 0.42 + promFilament * 0.78 + promArch * 0.92, 0.0, 1.0));
            vec3 plasmaCol = evalBlackbody(cTemp, bbC0, bbC1, bbC2, bbC3);
            if (holdSunEase > 0.002) {
              vec3 eclipseCoronaCol = mix(vec3(0.92, 0.46, 0.08), vec3(1.0, 0.86, 0.48), clamp((cTemp - 3200.0) * 0.0002, 0.0, 1.0));
              plasmaCol = mix(plasmaCol, eclipseCoronaCol * 1.25, holdSunEase * 0.88);
            }
            if (errorMix > 0.002) {
              plasmaCol = mix(plasmaCol, vec3(0.95, 0.18, 0.05) * 1.2, errorMix * 0.75);
            }
            if (pSunMix > 0.002) {
              float pHeat = clamp(chromoShell * 0.65 + dipoleArch * 0.75 + promFilament * 0.85, 0.0, 1.0);
              vec3 pCoronaCol = mix(
                vec3(0.55, 0.010, 0.014),
                mix(vec3(0.96, 0.036, 0.018), vec3(1.0, 0.54, 0.14), pHeat * pHeat),
                clamp((cTemp - 3200.0) * 0.0002381, 0.0, 1.0)
              );
              plasmaCol = mix(plasmaCol, pCoronaCol, pSunMix * 0.92);
              rho *= 1.0 + 0.32 * pSunMix;
            }

            float onDiskScale = onDisk ? mix(mix(0.42, 0.12, pSunMix), 0.03, holdSunEase) : 1.38;
            float diskWeight = onDiskScale * mix(0.36, 1.0, coronaCalm);
            color += plasmaCol * rho * stepSize * diskWeight;
            coronaVis += rho * stepSize * 0.92 * mix(0.38, 1.0, coronaCalm);
          }
        }
      }

      /* 3. Wide Optical HDR Bloom + Crisp Chromospheric Limb Ring & Petrova Astrophage Swarm */
      float hPerp = max(dPerp - 0.96, 0.0);
      float baseDiskBloomMask = mix(0.35, 0.08, pSunMix) + mix(0.65, 0.92, pSunMix) * smoothstep(0.35, 0.96, dPerp);
      float diskBloomMask = mix(baseDiskBloomMask, smoothstep(0.965, 1.005, dPerp), holdSunEase);
      float bloom = (0.56 * exp(-hPerp * 2.15) + 0.32 / (1.0 + hPerp * hPerp * 3.8)) * smoothstep(mix(1.52, 2.38, coronaCalm), 0.95, dPerp) * diskBloomMask * mix(0.28, 1.0, coronaCalm);
      vec3 bloomCol = mix(evalBlackbody(5100.0, bbC0, bbC1, bbC2, bbC3), vec3(0.96, 0.038, 0.018) * 1.55, pSunMix * 0.90);
      bloomCol = mix(bloomCol, vec3(1.0, 0.62, 0.16) * 1.25, holdSunEase * 0.85);
      float baseChromoLimb = exp(-(dPerp - 0.996) * (dPerp - 0.996) * 280.0) * (1.0 - pSunMix * 0.85) * coronaCalm * (1.0 + 0.45 * queuedMix + 0.62 * airglowMix);
      color += bloomCol * bloom * (0.68 + 0.24 * pSunMix) + evalBlackbody(7800.0, bbC0, bbC1, bbC2, bbC3) * baseChromoLimb * 0.75;
      coronaVis += baseChromoLimb * 0.45;

      if (holdMix > 0.002) {
        vec4 sunDiamond = evalDiamondEclipse(p, r2d, dPerp, sunLimbAa, detailLod, holdMix, uTime, baseHue, true);
        color += sunDiamond.rgb;
        coronaVis = max(coronaVis, sunDiamond.a);
      }

      if (pSunMix > 0.002) {
        /* Razor-bright golden-white chromospheric ring around dPerp=0.995 + fine Cartesian pinpoint embers */
        float chromoRing = exp(-(dPerp - 0.995) * (dPerp - 0.995) * 240.0) * pSunEase;
        color += (vec3(1.0, 0.34, 0.04) * 1.10 + vec3(1.0, 0.94, 0.54) * 1.85) * chromoRing;
        coronaVis += chromoRing * 0.65;

        vec2 sSunFine = bodySparkCell(p * 21.0 + vec2(-uTime * 0.65, 11.3), 0.52, 34.0, uTime * 3.8);
        vec2 sSunHero = bodySparkCell(p * 12.5 + vec2(17.1, -uTime * 0.48), 0.38, 38.0, uTime * 4.9);
        float sunSparkEnv = smoothstep(0.88, 1.02, dPerp) * exp(-max(0.0, dPerp - 1.04) * 2.8) * pSunEase;
        float sunSpCore = (sSunFine.x * 1.05 + sSunHero.x * 1.65) * sunSparkEnv;
        float sunSpHalo = (sSunFine.y * 0.72 + sSunHero.y * 1.10) * sunSparkEnv;
        color += vec3(0.96, 0.04, 0.02) * sunSpHalo * 1.15 + vec3(1.0, 0.38, 0.06) * sunSpCore * 1.35 + vec3(1.0, 0.92, 0.52) * pow(max(sunSpCore, 0.0), 1.5) * 1.25;
        coronaVis += (sunSpCore + sunSpHalo) * 0.38;
      }

      /* Coronal prominence eruption hotspot where a Petrova plume leaves the solar limb */
      vec2 rSunDir = r2d > 1e-4 ? p / r2d : vec2(1.0, 0.0);
      float cSunA = uPetrovaContactA.w > 0.002 ? max(0.0, dot(rSunDir, cSunDirA)) : 0.0;
      float cSunB = uPetrovaContactB.w > 0.002 ? max(0.0, dot(rSunDir, cSunDirB)) : 0.0;
      float cSunA4 = cSunA * cSunA * cSunA * cSunA;
      float cSunB4 = cSunB * cSunB * cSunB * cSunB;
      float sunErupt = (cSunA4 * cSunA4 * uPetrovaContactA.w + cSunB4 * cSunB4 * uPetrovaContactB.w) *
        exp(-(dPerp - 1.01) * (dPerp - 1.01) * 18.0);
      color += (vec3(1.0, 0.38, 0.06) + vec3(1.0, 0.92, 0.50) * 0.75) * sunErupt * 0.95;
      coronaVis += sunErupt * 0.55;

      float edgeMask = 1.0 - smoothstep(1.18, 1.56, r2d);
      color = aces(color * 0.92) * edgeMask;

      /* Subtle film grain on the photosphere & inner corona (attenuated at small pixel sizes to prevent shimmer) */
      float lum = dot(color, vec3(0.2126, 0.7152, 0.0722));
      float grain = hash13(vec3(p * 260.0, fract(uTime) * 731.0)) - 0.5;
      color = max(vec3(0.0), color + grain * 0.010 * detailLod * clamp(lum * 2.5, 0.0, 1.0) * edgeMask);

      float coreAlpha = diskCoverage;
      float glowAlpha = clamp(max(lum * 0.92, coronaVis * 0.65), 0.0, 0.95);
      float alpha = clamp(max(coreAlpha, glowAlpha), 0.0, 1.0) * edgeMask;
      float a0 = alpha * uFade;
      if (a0 < 0.003 && length(color) < 0.003) discard;
      gl_FragColor = vec4(color * uFade, a0);
    }
  `;

  const BODY_RINGED_FRAGMENT = `${GLSL_BODY_UNIFORMS}${GLSL_BODY_CORE_EXT}${GLSL_BODY_RIDGED_FAST}${GLSL_BODY_PLANET_COMMON}
    float fbm3(vec3 p) {
      float a = 0.5;
      float s = 0.0;
      for (int i = 0; i < 5; i++) {
        s += a * noise3(p);
        p = M3 * p * 2.02;
        a *= 0.5;
      }
      return s;
    }

    void main() {
      vec2 p = (vUv * 2.0 - 1.0) * 1.6;
      vec2 dpDx = dFdx(p);
      vec2 dpDy = dFdy(p);
      float r2d = length(p);
      if (r2d > 1.68) discard;

      vec3 cw, cu, cv, ro, rd, vividPlanetHue, L_atmo, sunSpectral;
      float b, disc, dPerp, limbAa, detailLod, spin, eqPitch, tiltZ;
      float airglowMix, holdMix, holdLightMix, queuedMix, dreamMix, errorMix;
      evalPlanetBasis(
        p, cw, cu, cv, ro, rd, vividPlanetHue, L_atmo, sunSpectral,
        b, disc, dPerp, limbAa, detailLod, spin, eqPitch, tiltZ,
        airglowMix, holdMix, holdLightMix, queuedMix, dreamMix, errorMix
      );
      vec3 L = L_atmo;

      float tSphere = 1e6;
      bool hitSphere = false;
      vec3 sphereCol = vec3(0.0);
      float sphereAlpha = 0.0;
      vec3 ringN = normalize(rotZ(rotX(vec3(0.0, 1.0, 0.0), eqPitch), tiltZ));

      /* 1. Volumetric Rayleigh + Mie Atmospheric Pass (adaptive jittered steps) */
      float atmosR = 1.12;
      vec3 betaR = mix(uColour, vec3(0.28, 0.66, 1.0), 0.56) * 4.6;
      vec3 betaM = mix(uColour, sunSpectral, 0.62) * 3.2;
      float jitter = hash13(vec3(p * 173.0, fract(uTime) * 73.0));
      vec4 atmo = computeAtmosphere(
        ro, rd, L_atmo, sunSpectral * 5.6,
        1.0, atmosR, betaR, betaM, 7.6, 3.0, 0.77, spin, false, jitter, detailLod
      );
      vec4 stormState = evalGeomagneticStorm(vec3(p, 0.0), dPerp, detailLod, errorMix, uTime);

      /* 2. Cyclone Cloud Deck over Deep Ocean (coaxial with ringN & moon orbits) */
      if (dPerp < 1.0 + limbAa * 0.45) {
        hitSphere = true;
        tSphere = -b - sqrt(max(disc, 0.0));
        vec3 sp = ro + rd * tSphere;
        vec3 N = normalize(sp);
        vec3 V = -rd;
        vec3 q = rotY(rotX(rotZ(sp, -tiltZ), -eqPitch), -spin);
        vec3 vLocal = rotY(rotX(rotZ(V, -tiltZ), -eqPitch), -spin);
        vec3 lLocal = rotY(rotX(rotZ(L, -tiltZ), -eqPitch), -spin);

        float ndotl = dot(N, L);
        float ndotv = max(dot(N, V), 0.0);
        float fresnel = pow(max(1.0 - ndotv, 1e-4), 2.85);
        float daySide = smoothstep(-0.16, 0.42, ndotl) * (0.45 + 0.55 * clamp(ndotl + 0.25, 0.0, 1.0));

        /* Ring shadow cast onto the planet along L */
        float ringShadow = 1.0;
        float denomL = dot(L, ringN);
        if (abs(denomL) > 1e-4) {
          float tShadow = -dot(sp, ringN) / denomL;
          if (tShadow > 0.0) {
            vec3 spRing = sp + L * tShadow;
            float sr = length(spRing);
            if (sr > 1.22 && sr < 1.56) {
              float cass = 1.0 - 0.82 * exp(-pow((sr - 1.39) * 32.0, 2.0));
              ringShadow = 1.0 - 0.32 * cass * smoothstep(1.22, 1.28, sr) * (1.0 - smoothstep(1.50, 1.56, sr));
            }
          }
        }

        float twilight = smoothstep(0.32, 0.0, ndotl) * smoothstep(-0.12, 0.04, ndotl);
        vec3 grazingTint = mix(vec3(1.0, 0.68, 0.42), mix(uColour, vec3(1.0, 0.75, 0.52), 0.5), 0.55);
        vec3 localSun = sunSpectral * mix(vec3(1.0), grazingTint, twilight * 0.45);

        float swirl = fbm3_vol(q * 3.1 + vec3(uTime * 0.011, 0.0, uTime * 0.007));
        float c0 = fbm3(q * 4.6 + vec3(swirl * 1.65));
        float cL = fbm3_vol((q + lLocal * 0.07) * 4.6 + vec3(swirl * 1.65));
        float cloudGrad = clamp((c0 - cL) * 2.6 + 0.48, 0.0, 1.0);
        float clouds = smoothstep(0.40, 0.74, c0);
        float cloudShadow = 1.0 - clouds * 0.52;

        vec3 seaSurface = mix(uDeep * 0.38, uColour * 0.78, swirl) * cloudShadow;
        vec3 cloudTop = mix(uColour * 0.92, mix(uInk, sunSpectral, 0.35), 0.55 * cloudGrad);
        vec3 albedo = mix(seaSurface, cloudTop, clouds * 0.84);

        float diff = orenNayar(N, V, L, 0.42) * pow(clamp((ndotl + 0.08) / 1.08, 0.0, 1.0), 1.24) * smoothstep(-0.08, 0.12, ndotl) * ringShadow;
        vec3 H = normalize(L + V);
        float spec = pow(max(dot(N, H), 0.0), 32.0) * (1.0 - clouds * 0.82) * diff;

        sphereCol = albedo * (0.0003 + 1.56 * diff * localSun) + localSun * spec * 0.62;
        vec3 nCycLocal = normalize(q);
        sphereCol +=
          evalPetrovaSurfaceLight(N, V, nCycLocal, nCycLocal, vLocal, cu, cv, cw, eqPitch, tiltZ, spin, 1.0 - clouds * 0.82, clouds, albedo, uPetrovaContactA) +
          evalPetrovaSurfaceLight(N, V, nCycLocal, nCycLocal, vLocal, cu, cv, cw, eqPitch, tiltZ, spin, 1.0 - clouds * 0.82, clouds, albedo, uPetrovaContactB);

        sphereAlpha = 1.0 - smoothstep(1.0 - limbAa * 0.92, 1.0 + limbAa * 0.48, dPerp);
        sphereCol = applyPlanetSurfaceStatesAndAtmo(
          sphereCol, N, V, q, ndotl, ndotv, fresnel, daySide, 1.95, ringShadow,
          dPerp, detailLod, vividPlanetHue, sunSpectral, atmo,
          airglowMix, holdLightMix, queuedMix, dreamMix, errorMix,
          0.64 + 0.52 * fresnel, 0.18 + 0.30 * fresnel
        );
      }

      /* 3. Analytic Ray-Plane Intersection for 3D Keplerian Ring System (lit by Helios + Mie scatter) */
      vec3 ringCol = vec3(0.0);
      float ringAlpha = 0.0;
      float ringOcc = 0.0;
      float ringPattern = 0.0;
      float tRing = 1e6;
      float denom = dot(rd, ringN);
      if (abs(denom) > 1e-4) {
        tRing = -dot(ro, ringN) / denom;
        if (tRing > 0.0) {
          vec3 rpCenter = ro + rd * tRing;
          float rrCenter = length(rpCenter);
          vec3 rdDx = normalize(cw * 6.0 + cu * (p.x + dpDx.x) + cv * (p.y + dpDx.y));
          vec3 rdDy = normalize(cw * 6.0 + cu * (p.x + dpDy.x) + cv * (p.y + dpDy.y));
          float tRingDx = -dot(ro, ringN) / sign(denom) / max(abs(dot(rdDx, ringN)), 1e-4);
          float tRingDy = -dot(ro, ringN) / sign(denom) / max(abs(dot(rdDy, ringN)), 1e-4);
          float drDx = length(ro + rdDx * tRingDx) - rrCenter;
          float drDy = length(ro + rdDy * tRingDy) - rrCenter;
          float ringAa = clamp(max(length(vec2(drDx, drDy)), fwidth(rrCenter) * 0.7071), 0.0025, 0.095);
          if (rrCenter > 1.16 - ringAa * 2.5 && rrCenter < 1.62 + ringAa * 2.5) {
            float attenMacro = exp(-0.5 * (42.0 * ringAa) * (42.0 * ringAa));
            float attenMed = exp(-0.5 * (85.0 * ringAa) * (85.0 * ringAa));
            float attenFine = exp(-0.5 * (210.0 * ringAa) * (210.0 * ringAa));
            float sigmaCassini = sqrt(0.0294 * 0.0294 + ringAa * ringAa * 0.85);
            float cassiniNorm = 0.0294 / sigmaCassini;

            float rr = rrCenter;
            float kep = uTime * 0.19 / pow(max(rr, 1.0), 1.5);
            vec3 rRot = rotY(rotX(rotZ(rpCenter, -tiltZ), -eqPitch), -kep);
            float rNoise = attenMacro > 0.02 ? (fbm3_vol(rRot * 4.5) - 0.5) * attenMacro : 0.0;

            /* 4-tap Rotated Grid Super-Sampling (RGSS) across the sub-pixel footprint */
            float envSum = 0.0;
            float patSum = 0.0;
            for (int tap = 0; tap < 4; tap++) {
              vec2 rgssOffset = tap == 0
                ? vec2(0.125, 0.375)
                : tap == 1
                  ? vec2(-0.375, 0.125)
                  : tap == 2
                    ? vec2(0.375, -0.125)
                    : vec2(-0.125, -0.375);
              vec2 pTap = p + dpDx * rgssOffset.x + dpDy * rgssOffset.y;
              vec3 rdTap = normalize(cw * 6.0 + cu * pTap.x + cv * pTap.y);
              float denomTap = dot(rdTap, ringN);
              float tTap = abs(denomTap) > 1e-4 ? -dot(ro, ringN) / denomTap : tRing;
              vec3 rp = ro + rdTap * max(tTap, 0.0);
              float rrTap = length(rp);
              float macroBanding = 0.5 + 0.5 * sin((rrTap - 1.22) * 42.0 + rNoise * 2.2) * attenMacro;
              float ringlets = 0.5 + 0.5 * sin((rrTap - 1.22) * 85.0 + rNoise * 5.0) * attenMed;
              float fineRinglets = 0.5 + 0.5 * sin((rrTap - 1.22) * 210.0 - rNoise * 3.2) * attenFine;
              float tapPattern = clamp(macroBanding * 0.34 + ringlets * 0.48 + fineRinglets * 0.18, 0.0, 1.0);
              float cassiniTap = 1.0 - 0.85 * cassiniNorm * exp(-0.5 * pow((rrTap - 1.39) / sigmaCassini, 2.0));
              float innerEdge = smoothstep(1.22 - ringAa * 0.95, 1.265 + ringAa * 0.95, rrTap);
              float outerEdge = 1.0 - smoothstep(1.505 - ringAa * 0.95, 1.56 + ringAa * 0.95, rrTap);
              float tapEnv = innerEdge * outerEdge * cassiniTap;
              envSum += tapEnv;
              patSum += tapPattern * tapEnv;
            }
            float bandEnvelope = envSum * 0.25;
            ringPattern = envSum > 1e-4 ? clamp(patSum / envSum, 0.0, 1.0) : 0.5;
            float bSh = dot(rpCenter, L_atmo);
            float shDist = sqrt(max(0.0, dot(rpCenter, rpCenter) - bSh * bSh));
            float inPlanetShadow = bSh < 0.0 ? mix(0.62, 1.0, smoothstep(0.86, 1.08, shDist)) : 1.0;
            float cosScatter = dot(rd, L_atmo);
            float ringMie = 1.32 + 1.45 * phaseMie(cosScatter, 0.72) + 0.68 * pow(max(-cosScatter, 0.0), 1.4);
            ringAlpha = bandEnvelope * (0.46 + 0.54 * ringPattern) * 0.88;
            ringOcc = bandEnvelope * (0.76 + 0.20 * ringPattern);
            vec3 ringDark = uDeep * 0.24;
            vec3 ringBright = mix(uColour, uInk, 0.48);
            vec3 ringBase = mix(ringDark, ringBright, smoothstep(0.08, 0.92, ringPattern));
            ringCol = ringBase * sunSpectral * (0.86 * ringMie) * inPlanetShadow;
          }
        }
      }

      float atmoEdgeMask = 1.0 - smoothstep(1.38, 1.54, r2d);
      float ringEdgeMask = 1.0 - smoothstep(1.62, 1.68, r2d);
      ringAlpha *= ringEdgeMask;
      ringOcc *= ringEdgeMask;
      vec3 petrovaSplashHdr =
        (evalPetrovaPlanetSplash(p, r2d, uPetrovaContactA, uTime) +
         evalPetrovaPlanetSplash(p, r2d, uPetrovaContactB, uTime + 3.7)) *
        atmoEdgeMask;

      vec4 vocalGlow = evalVocalAirglow(dPerp, vividPlanetHue, sunSpectral, airglowMix, uTime);
      vec4 eclipseDiamond = evalDiamondEclipse(
        p, r2d, dPerp, limbAa, detailLod, holdMix, uTime, vividPlanetHue, false
      );
      vec3 stateExoHdr =
        (vocalGlow.rgb + eclipseDiamond.rgb + stormState.rgb * 0.72) * atmoEdgeMask;
      float stateExoAlpha =
        clamp(max(max(vocalGlow.a, eclipseDiamond.a), stormState.a), 0.0, 0.95) * atmoEdgeMask;

      bool ringInFrontOfLimb = (ringAlpha > 0.0) && (tRing < -b);
      vec3 atmoHalo = atmo.rgb * 1.35 * atmoEdgeMask * (ringInFrontOfLimb ? (1.0 - ringOcc) : 1.0);
      vec3 ringHalo = ringCol * ringAlpha * (ringInFrontOfLimb ? 1.0 : (1.0 - atmo.a * 0.35));
      vec3 bgHalo = atmoHalo + ringHalo;
      vec3 col = vec3(0.0);
      float alpha = 0.0;
      if (hitSphere) {
        vec3 exoBg = bgHalo + stormState.rgb * 0.72 * atmoEdgeMask;
        vec3 diskCol = mix(exoBg, sphereCol, sphereAlpha);
        if (ringAlpha > 0.0 && tRing < tSphere) {
          vec3 frontRingHdr = mix(ringCol * 0.38, ringCol, ringPattern);
          diskCol = mix(diskCol, frontRingHdr, ringOcc * sphereAlpha);
        }
        diskCol += petrovaSplashHdr * 1.32 + (vocalGlow.rgb * mix(1.0, 0.52, sphereAlpha) + eclipseDiamond.rgb) * atmoEdgeMask;
        vec3 diskTone = aces(diskCol * 0.96);
        float diskLuma = max(diskTone.r, max(diskTone.g, diskTone.b));
        float haloAlpha = clamp(max(max(diskLuma * 0.95, ringAlpha), stateExoAlpha), 0.0, 0.95);
        alpha = mix(haloAlpha, 1.0, sphereAlpha);
        col = alpha > 1e-3 ? diskTone / max(alpha, 1e-3) : vec3(0.0);
      } else {
        vec3 haloHdr = bgHalo + petrovaSplashHdr * 1.32 + stateExoHdr;
        vec3 haloTone = aces(haloHdr * 0.96);
        float haloLuma = max(haloTone.r, max(haloTone.g, haloTone.b));
        alpha = clamp(max(max(haloLuma * 0.95, ringAlpha), stateExoAlpha), 0.0, 0.95);
        col = alpha > 1e-3 ? haloTone / alpha : vec3(0.0);
      }

      float a = alpha * uFade;
      if (a < 0.003) discard;
      gl_FragColor = vec4(col * a, a);
    }
  `;

  const BODY_GAS_FRAGMENT = `${GLSL_BODY_UNIFORMS}${GLSL_BODY_CORE_EXT}${GLSL_BODY_RIDGED_FAST}${GLSL_BODY_PLANET_COMMON}
    /* Double-domain-warped 3D Jovian zonal jet streams, asymmetric belts & Kelvin-Helmholtz festoons */
    float gasCloudDensity(vec3 q, float t, float rigor) {
      float bandFreq = 5.2 + rigor * 2.6;
      float jetSpeed = sin(q.y * bandFreq * 3.14159265) * 0.032;
      vec3 qJet = rotY(q, t * jetSpeed);
      vec3 qAniso = vec3(qJet.x * 2.15, qJet.y * 5.2, qJet.z * 2.15);
      vec2 w1xy = vec2(
        fbm2(qAniso + vec3(t * 0.012, 0.0, 0.0)),
        fbm2(qAniso + vec3(0.0, t * 0.010, 3.7))
      ) - 0.5;
      vec3 w1 = vec3(w1xy, (w1xy.x - w1xy.y) * 0.7);
      vec2 w2xy = vec2(
        fbm2(qAniso * 2.05 + w1 * 1.45 + vec3(0.0, -t * 0.014, 1.3)),
        fbm2(qAniso * 2.05 + w1 * 1.45 + vec3(2.7, t * 0.012, 0.0))
      ) - 0.5;
      vec3 w2 = vec3(w2xy, (w2xy.y - w2xy.x) * 0.7);
      float turbScale = mix(1.18, 0.58, rigor);
      float lat = q.y * bandFreq + (w1.y * 0.52 + w2.x * 0.28) * turbScale;
      float primaryZone = 0.5 + 0.5 * cos(lat * 3.14159265);
      float subHarmonic = 0.5 + 0.5 * sin(lat * 1.5707963 - 0.65);
      float ribbon = 0.5 + 0.5 * cos(lat * 6.2831853 + w1.x * 2.4);
      float eddies = fbm3_vol(vec3(qJet.x * 3.4, qJet.y * 8.2, qJet.z * 3.4) + w1 * 1.35 + w2 * 0.85);
      return clamp(primaryZone * 0.44 + subHarmonic * 0.22 + ribbon * 0.16 + eddies * 0.18, 0.0, 1.0);
    }

    float gasCloudDensityFast(vec3 q, float t, float rigor) {
      float bandFreq = 5.2 + rigor * 2.6;
      float jetSpeed = sin(q.y * bandFreq * 3.14159265) * 0.032;
      vec3 qJet = rotY(q, t * jetSpeed);
      vec3 qAniso = vec3(qJet.x * 2.15, qJet.y * 5.2, qJet.z * 2.15);
      vec2 w1xy = vec2(
        fbm2(qAniso + vec3(t * 0.012, 0.0, 0.0)),
        fbm2(qAniso + vec3(0.0, t * 0.010, 3.7))
      ) - 0.5;
      vec3 w1 = vec3(w1xy, (w1xy.x - w1xy.y) * 0.7);
      float turbScale = mix(1.18, 0.58, rigor);
      float lat = q.y * bandFreq + w1.y * 0.62 * turbScale;
      float primaryZone = 0.5 + 0.5 * cos(lat * 3.14159265);
      float subHarmonic = 0.5 + 0.5 * sin(lat * 1.5707963 - 0.65);
      float ribbon = 0.5 + 0.5 * cos(lat * 6.2831853 + w1.x * 2.4);
      float eddies = fbm2(vec3(qJet.x * 3.4, qJet.y * 8.2, qJet.z * 3.4) + w1 * 1.45);
      return clamp(primaryZone * 0.44 + subHarmonic * 0.22 + ribbon * 0.16 + eddies * 0.18, 0.0, 1.0);
    }

    void main() {
      vec2 p = (vUv * 2.0 - 1.0) * 1.6;
      float r2d = length(p);
      float stateHaloMix = max(max(uStateMix.x, uStateMix.y), max(max(uStateMix.z, uStateMix.w), uAuxMix.z));
      float maxPlanetR = (max(uPetrovaContactA.w, uPetrovaContactB.w) > 0.002 || stateHaloMix > 0.002) ? 1.38 : 1.15;
      if (r2d > maxPlanetR) discard;

      vec3 cw, cu, cv, ro, rd, vividPlanetHue, L_atmo, sunSpectral;
      float b, disc, dPerp, limbAa, detailLod, spin, eqPitch, tiltZ;
      float airglowMix, holdMix, holdLightMix, queuedMix, dreamMix, errorMix;
      evalPlanetBasis(
        p, cw, cu, cv, ro, rd, vividPlanetHue, L_atmo, sunSpectral,
        b, disc, dPerp, limbAa, detailLod, spin, eqPitch, tiltZ,
        airglowMix, holdMix, holdLightMix, queuedMix, dreamMix, errorMix
      );
      vec3 L = L_atmo;

      bool hitSphere = false;
      vec3 sphereCol = vec3(0.0);
      float sphereAlpha = 0.0;

      /* 1. Volumetric Rayleigh + Mie Atmospheric Pass */
      vec3 betaR = mix(uColour, vec3(0.96, 0.74, 0.40), 0.42) * 3.8;
      vec3 betaM = mix(uColour, sunSpectral, 0.62) * 5.6;
      float jitter = hash13(vec3(p * 173.0, fract(uTime) * 73.0));
      vec4 atmo = computeAtmosphere(
        ro, rd, L_atmo, sunSpectral * 5.6,
        1.0, 1.13, betaR, betaM, 5.4, 2.8, 0.80, spin, true, jitter, detailLod
      );
      vec4 stormState = evalGeomagneticStorm(vec3(p, 0.0), dPerp, detailLod, errorMix, uTime);

      /* 2. Multi-Regime Jovian / Ice-Giant Super-Atmosphere */
      if (dPerp < 1.0 + limbAa * 0.45) {
        hitSphere = true;
        float tSphere = -b - sqrt(max(disc, 0.0));
        vec3 sp = ro + rd * tSphere;
        vec3 N = normalize(sp);
        vec3 V = -rd;
        vec3 q = rotY(rotX(rotZ(sp, -tiltZ), -eqPitch), -spin);
        vec3 lLocal = rotY(rotX(rotZ(L, -tiltZ), -eqPitch), -spin);
        vec3 vLocal = rotY(rotX(rotZ(V, -tiltZ), -eqPitch), -spin);

        float ndotl = dot(N, L);
        float ndotv = max(dot(N, V), 0.0);
        float fresnel = pow(max(1.0 - ndotv, 1e-4), 2.85);
        float daySide = smoothstep(-0.16, 0.42, ndotl) * (0.45 + 0.55 * clamp(ndotl + 0.25, 0.0, 1.0));

        float twilight = smoothstep(0.32, 0.0, ndotl) * smoothstep(-0.12, 0.04, ndotl);
        vec3 grazingTint = mix(vec3(1.0, 0.68, 0.42), mix(uColour, vec3(1.0, 0.75, 0.52), 0.5), 0.55);
        vec3 localSun = sunSpectral * mix(vec3(1.0), grazingTint, twilight * 0.45);

        vec3 gasSeedShift = vec3(
          sin(uShade * 41.3 + uTilt * 2.9) * 5.8,
          cos(uShade * 57.1 - uTilt * 3.4) * 5.8,
          sin(uShade * 29.3 + uTilt * 4.1) * 5.8
        );
        vec3 nLocal = normalize(q);
        float yLat = clamp(nLocal.y, -1.0, 1.0);
        float latAbs = abs(yLat);

        float bandFreq = 5.2 + uRigor * 2.6;
        float jetSpeed = sin(q.y * bandFreq * 3.14159265) * 0.032;
        vec3 qJet = rotY(q, uTime * jetSpeed) + gasSeedShift;

        float turbAmp = mix(1.18, 0.52, uRigor) * (0.85 + 0.30 * uEnergy);
        vec2 shearWarp = vec2(
          fbm2(vec3(qJet.x * 2.4, qJet.y * 5.8, qJet.z * 2.4) + vec3(uTime * 0.015, 0.0, 1.9)),
          fbm2(vec3(qJet.x * 2.4, qJet.y * 5.8, qJet.z * 2.4) + vec3(0.0, -uTime * 0.013, 5.1))
        ) - 0.5;

        float spotHemisphere = sin(uShade * 31.7 + uTilt * 1.9) >= 0.0 ? 1.0 : -1.0;
        float spotLat = spotHemisphere * (0.23 + 0.10 * cos(uShade * 23.1));
        float cosSpotLat = sqrt(max(0.0, 1.0 - spotLat * spotLat));
        float spotPhi = (uShade - 0.60) * 3.4 + 0.38 * sin(uShade * 47.3) - uTime * 0.0085;
        vec3 spotDir = vec3(cosSpotLat * sin(spotPhi), spotLat, cosSpotLat * cos(spotPhi));
        vec3 spotEast = normalize(vec3(cos(spotPhi), 0.0, -sin(spotPhi)));

        float dotFront = dot(nLocal, spotDir);
        float frontVis = smoothstep(0.35, 0.68, abs(dotFront));
        vec3 activeSpotDir = dotFront >= 0.0 ? spotDir : vec3(-spotDir.x, spotDir.y, -spotDir.z);
        vec3 activeSpotEast = dotFront >= 0.0 ? spotEast : -spotEast;
        vec3 activeSpotNorth = cross(activeSpotDir, activeSpotEast);
        float stormScale = dotFront >= 0.0 ? 1.0 : 0.76;

        float dxRaw = dot(nLocal - activeSpotDir, activeSpotEast) + shearWarp.x * 0.032;
        float dyRaw = dot(nLocal - activeSpotDir, activeSpotNorth) + shearWarp.y * 0.020;
        float dxSpot = dxRaw / (0.245 * stormScale);
        float dySpot = dyRaw / (0.135 * stormScale);
        float rSpot2 = dxSpot * dxSpot + dySpot * dySpot;
        float rSpot = sqrt(rSpot2);

        float swirlAngle = (1.0 - smoothstep(0.0, 1.25, rSpot)) * (3.2 + uEnergy * 1.3) * (-spotHemisphere) - uTime * (0.085 + uEnergy * 0.045);
        float csSwirl = cos(swirlAngle);
        float snSwirl = sin(swirlAngle);
        vec2 pSwirl = vec2(dxSpot * csSwirl - dySpot * snSwirl, dxSpot * snSwirl + dySpot * csSwirl);
        float spiralNoise = rSpot < 1.55
          ? fbm3_vol(vec3(pSwirl * 3.2, uShade * 17.3 + uTime * 0.018) + gasSeedShift * 0.25)
          : 0.5;
        float spiralArm = smoothstep(0.26, 0.78, spiralNoise);

        float greatSpot = smoothstep(1.12, 0.24, rSpot) * frontVis;
        float spotEye = smoothstep(0.48, 0.06, rSpot) * greatSpot;
        float wallRing = (rSpot - 0.70) * 3.1;
        float spotWall = exp(-wallRing * wallRing) * (0.55 + 0.45 * spiralArm) * frontVis;
        float moatRing = (rSpot - 1.12) * 2.8;
        float spotMoat = exp(-moatRing * moatRing) * 0.35 * frontVis;

        float wakeLon = dxRaw * (-spotHemisphere);
        float wakeBand = (yLat - spotLat) * 8.5;
        float spotWake = smoothstep(0.06, 0.30, wakeLon) * exp(-max(0.0, wakeLon - 0.14) * 3.0) * exp(-wakeBand * wakeBand) * frontVis;
        float latDeflect = (yLat - spotLat) * exp(-rSpot2 * 1.10) * 0.38 * frontVis;

        float pearlLat = -spotHemisphere * (0.46 + 0.06 * sin(uShade * 19.3));
        float cosPearlLat = sqrt(max(0.0, 1.0 - pearlLat * pearlLat));
        float pearlPhi = spotPhi + 0.48 + uTime * 0.013;
        vec3 pearlDir = vec3(cosPearlLat * sin(pearlPhi), pearlLat, cosPearlLat * cos(pearlPhi));
        vec3 pearlEast = normalize(vec3(cos(pearlPhi), 0.0, -sin(pearlPhi)));
        vec3 pearlNorth = cross(pearlDir, pearlEast);
        float pearlVis = smoothstep(0.45, 0.75, dot(nLocal, pearlDir));
        vec2 dPearl = vec2(
          (dot(nLocal - pearlDir, pearlEast) + shearWarp.x * 0.028) / 0.155,
          (dot(nLocal - pearlDir, pearlNorth) + shearWarp.y * 0.018) / 0.068
        );
        float rPearl = length(dPearl);
        float pearlOval = smoothstep(1.05, 0.25, rPearl) * (0.55 + 0.45 * spiralArm) * pearlVis * 0.52;

        vec3 qDeflected = vec3(q.x, q.y + latDeflect, q.z) + gasSeedShift;
        float baseDensity = gasCloudDensity(qDeflected, uTime, uRigor);
        float hCenterFast = gasCloudDensityFast(qDeflected, uTime, uRigor);
        float yWarped = yLat + latDeflect + shearWarp.y * 0.082 * turbAmp;

        float eqDist = yWarped / 0.155;
        float equatorialZone = exp(-eqDist * eqDist) * (0.82 + 0.18 * cos(yWarped * 32.0 + shearWarp.x * 2.6));
        float southBeltDist = (yWarped - spotLat * 0.92) / 0.118;
        float northBeltDist = (yWarped + spotLat * 0.86) / 0.098;
        float tropicalBelts = clamp(exp(-southBeltDist * southBeltDist) * 0.92 + exp(-northBeltDist * northBeltDist) * 0.76, 0.0, 1.0);
        float tempWaves = 0.5 + 0.5 * cos((yWarped * bandFreq + shearWarp.x * 0.35 * turbAmp) * 3.14159265);
        float fineRibbons = 0.5 + 0.5 * sin((yWarped * bandFreq * 2.2 + shearWarp.y * 1.2) * 3.14159265);

        float zonalProfile = clamp(
          mix(baseDensity * 0.58 + tempWaves * 0.28 + fineRibbons * 0.14, 0.90, equatorialZone * 0.72) *
          (1.0 - tropicalBelts * 0.62),
          0.0,
          1.0
        );

        float shearEdge = exp(-pow((abs(yWarped) - 0.16) * 10.5, 2.0)) + 0.65 * exp(-pow((abs(yWarped) - 0.42) * 11.0, 2.0));
        vec3 qFestoon = vec3(qJet.x * 3.2 + yWarped * 4.8, qJet.y * 7.8, qJet.z * 3.2 - yWarped * 4.8);
        float khWave = ridged3_fast(qFestoon + vec3(shearWarp * 1.5, uTime * 0.02));
        float festoon = smoothstep(0.48, 0.84, khWave) * shearEdge * mix(0.92, 0.40, uRigor);
        float wakePlume = spotWake * smoothstep(0.36, 0.78, khWave);

        vec2 pPol = nLocal.xz / max(length(nLocal.xz), 1e-4);
        float polSpin = uTime * 0.028 + uShade * 6.2831853;
        float cp = cos(polSpin);
        float spPol = sin(polSpin);
        vec2 pRot = vec2(pPol.x * cp - pPol.y * spPol, pPol.x * spPol + pPol.y * cp);
        float cos2T = pRot.x * pRot.x - pRot.y * pRot.y;
        float cos6T = 4.0 * cos2T * cos2T * cos2T - 3.0 * cos2T;
        float polyWave = cos6T * (0.016 + 0.018 * uRigor) + shearWarp.x * 0.024 * (1.0 - uRigor * 0.5);
        float polarEdge = 0.68 + polyWave;
        float polarHood = smoothstep(polarEdge - 0.13, polarEdge + 0.10, latAbs);
        float vortexRing = (latAbs - (0.77 + polyWave * 0.80)) * 11.5;
        float polarEye = smoothstep(0.91, 0.985, latAbs);
        float polarVortex = clamp(exp(-vortexRing * vortexRing) * (0.60 + 0.40 * khWave) + polarEye * 0.78, 0.0, 1.0) * polarHood;

        float cloudHeight = zonalProfile;
        cloudHeight = mix(cloudHeight, 0.52 + 0.34 * khWave, festoon * 0.68);
        cloudHeight = mix(cloudHeight, 0.84, wakePlume * 0.72);
        cloudHeight = cloudHeight * (1.0 - spotMoat * 0.45);
        cloudHeight = mix(cloudHeight, 0.38 + 0.48 * spiralArm, greatSpot * 0.88);
        cloudHeight = max(cloudHeight, spotWall * 0.86);
        cloudHeight = mix(cloudHeight, mix(0.32, 0.78, uWarmth), spotEye * 0.78);
        cloudHeight = mix(cloudHeight, 0.78, pearlOval);
        cloudHeight = mix(cloudHeight, 0.28 + 0.42 * polarVortex, polarHood * 0.76);
        cloudHeight = clamp(cloudHeight, 0.0, 1.0);

        vec3 qSunStep = qDeflected + lLocal * 0.038;
        float hSunBase = gasCloudDensityFast(qSunStep, uTime, uRigor);
        vec3 nSunLocal = normalize(q + lLocal * 0.038);
        float dxSun = dot(nSunLocal - activeSpotDir, activeSpotEast) / (0.245 * stormScale);
        float dySun = dot(nSunLocal - activeSpotDir, activeSpotNorth) / (0.135 * stormScale);
        float rSpotSun = sqrt(dxSun * dxSun + dySun * dySun);
        float hSunSpot = smoothstep(1.12, 0.24, rSpotSun) * 0.28 + exp(-pow((rSpotSun - 0.70) * 3.1, 2.0)) * 0.35;
        float hSunGas = clamp(hSunBase * (1.0 - tropicalBelts * 0.42) + hSunSpot * frontVis, 0.0, 1.0);
        float gasReliefGrad = clamp((cloudHeight - hSunGas) * 2.6 + 0.52, 0.0, 1.0);

        vec3 gradCloud = vec3(0.0);
        if (detailLod > 0.08) {
          float epsG = 0.028;
          float hx = gasCloudDensityFast(qDeflected + vec3(epsG, 0.0, 0.0), uTime, uRigor);
          float hy = gasCloudDensityFast(qDeflected + vec3(0.0, epsG, 0.0), uTime, uRigor);
          float hz = gasCloudDensityFast(qDeflected + vec3(0.0, 0.0, epsG), uTime, uRigor);
          gradCloud = vec3(hCenterFast - hx, hCenterFast - hy, hCenterFast - hz) / epsG;
        }
        vec3 spotRadVec = activeSpotEast * dxSpot + activeSpotNorth * dySpot;
        vec3 gradSpot = (rSpot < 1.35 && frontVis > 0.05)
          ? spotRadVec * (spotWall - spotMoat * 0.45) * 1.85
          : vec3(0.0);
        vec3 totalGasGrad = gradCloud * 0.52 + gradSpot;
        vec3 nPertGas = normalize(nLocal + (totalGasGrad - nLocal * dot(nLocal, totalGasGrad)) * (0.048 + 0.037 * detailLod));

        vec3 warmAccent = mix(vec3(0.88, 0.46, 0.18), vec3(0.96, 0.68, 0.32), uShade);
        vec3 coolAccent = mix(vec3(0.12, 0.48, 0.78), vec3(0.28, 0.76, 0.88), uShade);
        vec3 chemAccent = mix(coolAccent, warmAccent, uWarmth);

        vec3 deepBeltCol = mix(
          uDeep * 0.46,
          mix(vec3(0.04, 0.09, 0.18), vec3(0.26, 0.09, 0.04), uWarmth),
          0.38
        );
        vec3 festoonCol = mix(uColour * 0.74, mix(uDeep * 0.85, chemAccent, 0.55), 0.46);
        vec3 midZoneCol = mix(uColour * 0.96, chemAccent, 0.22);
        vec3 highCirrusCol = mix(
          mix(uColour, uInk, 0.66),
          mix(vec3(0.90, 0.96, 1.0), vec3(1.0, 0.94, 0.82), uWarmth),
          0.36
        );
        vec3 polarHoodCol = mix(deepBeltCol * 0.88, mix(uDeep, chemAccent * 0.65, 0.35), 0.42);
        vec3 warmSpotCore = mix(uColour * 0.85, vec3(0.90, 0.28, 0.10), 0.68);
        vec3 coolSpotCore = mix(uDeep * 0.42, mix(uColour * 0.55, vec3(0.04, 0.14, 0.28), 0.55), 0.62);
        vec3 spotCoreCol = mix(coolSpotCore, warmSpotCore, smoothstep(0.15, 0.85, uWarmth));
        vec3 spotWallCol = mix(midZoneCol, mix(highCirrusCol, vec3(1.0, 0.78, 0.48), uWarmth * 0.6), 0.68);

        vec3 gasAlbedo = cloudHeight < 0.38
          ? mix(deepBeltCol, festoonCol, smoothstep(0.08, 0.38, cloudHeight))
          : cloudHeight < 0.68
            ? mix(festoonCol, midZoneCol, smoothstep(0.38, 0.68, cloudHeight))
            : mix(midZoneCol, highCirrusCol, smoothstep(0.68, 0.95, cloudHeight));

        gasAlbedo = mix(gasAlbedo, festoonCol * 1.12, festoon * 0.55);
        gasAlbedo = mix(gasAlbedo, highCirrusCol, wakePlume * 0.68);
        gasAlbedo = mix(gasAlbedo, deepBeltCol * 0.84, spotMoat * 0.55);
        vec3 vortexComposite = mix(spotCoreCol, spotWallCol, clamp(spiralArm * 0.58 + spotWall * 0.68 - spotEye * 0.42, 0.0, 1.0));
        gasAlbedo = mix(gasAlbedo, vortexComposite, clamp(greatSpot * 0.88 + spotWall * 0.48, 0.0, 1.0));
        gasAlbedo = mix(gasAlbedo, mix(midZoneCol, highCirrusCol, 0.65), pearlOval);
        vec3 polarComposite = mix(polarHoodCol, mix(midZoneCol, highCirrusCol, 0.52), polarVortex * 0.62);
        gasAlbedo = mix(gasAlbedo, polarComposite, polarHood * 0.76);

        float limbDarkG = 0.34 + 0.66 * pow(ndotv, 0.46);
        float horizonShadow = smoothstep(-0.10, 0.14, ndotl) * pow(clamp((ndotl + 0.08) / 1.08, 1e-4, 1.0), 1.22);
        float terminatorBoost = mix(0.62, 1.26, smoothstep(0.58, 0.02, abs(ndotl)));
        float cloudRelief = mix(1.0, mix(0.46, 1.38, gasReliefGrad), terminatorBoost);
        float diffGas = orenNayar(nPertGas, vLocal, lLocal, 0.52) * horizonShadow * cloudRelief * limbDarkG;

        vec3 hLocal = normalize(lLocal + vLocal);
        float highDeckMask = smoothstep(0.52, 0.88, cloudHeight) * (1.0 - polarHood * 0.55);
        float specCore = pow(max(dot(mix(nPertGas, nLocal, 0.65), hLocal), 1e-4), 26.0) * 0.34;
        float specSilk = pow(max(dot(nLocal, hLocal), 1e-4), 8.0) * 0.16;
        float cirrusSpec = (specCore + specSilk) * highDeckMask * max(ndotl, 0.0);

        float thermalDrive = clamp((uEnergy * 0.78 + uWarmth * 0.32 - 0.25) * 1.45, 0.0, 1.0);
        float deepRift = pow(clamp(1.0 - cloudHeight, 1e-4, 1.0), 3.2) * smoothstep(0.48, 0.82, khWave) * (1.0 - polarHood * 0.75);
        float stormFlash = spotWall * smoothstep(0.62, 0.88, spiralNoise);
        float nightMask = smoothstep(0.34, -0.18, ndotl);
        vec3 thermalTint = mix(vec3(0.95, 0.24, 0.04), mix(uColour, vec3(1.0, 0.80, 0.34), 0.65), 0.42);
        vec3 troposphericGlow = thermalTint * (deepRift * 0.72 + stormFlash * 0.58) * thermalDrive * (0.12 + 1.18 * nightMask);

        sphereCol = gasAlbedo * (0.0004 + 1.62 * diffGas * localSun) + localSun * cirrusSpec * 0.68 + troposphericGlow;
        sphereCol +=
          evalPetrovaSurfaceLight(N, V, nPertGas, nLocal, vLocal, cu, cv, cw, eqPitch, tiltZ, spin, 0.18, cloudHeight, gasAlbedo, uPetrovaContactA) +
          evalPetrovaSurfaceLight(N, V, nPertGas, nLocal, vLocal, cu, cv, cw, eqPitch, tiltZ, spin, 0.18, cloudHeight, gasAlbedo, uPetrovaContactB);

        sphereAlpha = 1.0 - smoothstep(1.0 - limbAa * 0.92, 1.0 + limbAa * 0.48, dPerp);
        sphereCol = applyPlanetSurfaceStatesAndAtmo(
          sphereCol, N, V, q, ndotl, ndotv, fresnel, daySide, 2.05, 1.0,
          dPerp, detailLod, vividPlanetHue, sunSpectral, atmo,
          airglowMix, holdLightMix, queuedMix, dreamMix, errorMix,
          0.18 + 0.94 * fresnel, 0.06 + 0.36 * fresnel
        );
      }

      vec4 outPix = finalizePlanetNoRing(
        p, r2d, dPerp, limbAa, detailLod, hitSphere, sphereCol, sphereAlpha,
        atmo, stormState, vividPlanetHue, sunSpectral, airglowMix, holdMix
      );
      float a = outPix.a * uFade;
      if (a < 0.003) discard;
      gl_FragColor = vec4(outPix.rgb * a, a);
    }
  `;

  const BODY_ROCKY_FRAGMENT = `${GLSL_BODY_UNIFORMS}${GLSL_BODY_CORE_EXT}${GLSL_BODY_VORONOI}${GLSL_BODY_RIDGED_FAST}${GLSL_BODY_PLANET_COMMON}
    vec2 ridged3_pair(vec3 p) {
      float a = 0.5;
      float s = 0.0;
      float norm = 0.0;
      float s3 = 0.0;
      float norm3 = 1.0;
      for (int i = 0; i < 5; i++) {
        float v = noise3(p);
        s += a * (1.0 - abs(v * 2.0 - 1.0));
        norm += a;
        if (i == 2) {
          s3 = s;
          norm3 = norm;
        }
        p = M3 * p * 2.04;
        a *= 0.48;
      }
      return vec2(s / max(norm, 1e-4), s3 / max(norm3, 1e-4));
    }

    void main() {
      vec2 p = (vUv * 2.0 - 1.0) * 1.6;
      float r2d = length(p);
      float stateHaloMix = max(max(uStateMix.x, uStateMix.y), max(max(uStateMix.z, uStateMix.w), uAuxMix.z));
      float maxPlanetR = (max(uPetrovaContactA.w, uPetrovaContactB.w) > 0.002 || stateHaloMix > 0.002) ? 1.38 : 1.15;
      if (r2d > maxPlanetR) discard;

      vec3 cw, cu, cv, ro, rd, vividPlanetHue, L_atmo, sunSpectral;
      float b, disc, dPerp, limbAa, detailLod, spin, eqPitch, tiltZ;
      float airglowMix, holdMix, holdLightMix, queuedMix, dreamMix, errorMix;
      evalPlanetBasis(
        p, cw, cu, cv, ro, rd, vividPlanetHue, L_atmo, sunSpectral,
        b, disc, dPerp, limbAa, detailLod, spin, eqPitch, tiltZ,
        airglowMix, holdMix, holdLightMix, queuedMix, dreamMix, errorMix
      );
      vec3 L = L_atmo;

      bool hitSphere = false;
      vec3 sphereCol = vec3(0.0);
      float sphereAlpha = 0.0;

      /* 1. Volumetric Rayleigh + Mie Atmospheric Pass */
      vec3 betaR = mix(uColour, vec3(0.28, 0.66, 1.0), 0.56) * 4.6;
      vec3 betaM = mix(uColour, sunSpectral, 0.62) * 3.2;
      float jitter = hash13(vec3(p * 173.0, fract(uTime) * 73.0));
      vec4 atmo = computeAtmosphere(
        ro, rd, L_atmo, sunSpectral * 5.6,
        1.0, 1.10, betaR, betaM, 7.6, 3.0, 0.77, spin, false, jitter, detailLod
      );
      vec4 stormState = evalGeomagneticStorm(vec3(p, 0.0), dPerp, detailLod, errorMix, uTime);

      /* 2. Multi-Biome Telluric World */
      if (dPerp < 1.0 + limbAa * 0.45) {
        hitSphere = true;
        float tSphere = -b - sqrt(max(disc, 0.0));
        vec3 sp = ro + rd * tSphere;
        vec3 N = normalize(sp);
        vec3 V = -rd;
        vec3 q = rotY(rotX(rotZ(sp, -tiltZ), -eqPitch), -spin);
        vec3 lLocal = rotY(rotX(rotZ(L, -tiltZ), -eqPitch), -spin);
        vec3 vLocal = rotY(rotX(rotZ(V, -tiltZ), -eqPitch), -spin);

        float ndotl = dot(N, L);
        float ndotv = max(dot(N, V), 0.0);
        float fresnel = pow(max(1.0 - ndotv, 1e-4), 2.85);
        float daySide = smoothstep(-0.16, 0.42, ndotl) * (0.45 + 0.55 * clamp(ndotl + 0.25, 0.0, 1.0));

        float twilight = smoothstep(0.32, 0.0, ndotl) * smoothstep(-0.12, 0.04, ndotl);
        vec3 grazingTint = mix(vec3(1.0, 0.68, 0.42), mix(uColour, vec3(1.0, 0.75, 0.52), 0.5), 0.55);
        vec3 localSun = sunSpectral * mix(vec3(1.0), grazingTint, twilight * 0.45);

        vec3 seedShift = vec3(
          sin(uShade * 43.7 + uTilt * 3.1) * 6.4,
          cos(uShade * 59.3 - uTilt * 2.7) * 6.4,
          sin(uShade * 31.9 + uTilt * 4.3) * 6.4
        );
        vec3 qTerra = q + seedShift;
        float hydroSeed = clamp((uShade - 0.45) / 0.30, 0.0, 1.0);
        float dryness = clamp((1.0 - hydroSeed) * 0.72 + (uWarmth - 0.5) * 0.24 + (uEnergy - 0.5) * 0.16, 0.0, 1.0);
        float seaThreshold = mix(0.54, 0.24, smoothstep(0.12, 0.90, dryness));

        vec3 tWarp = vec3(
          fbm2(qTerra * 1.42 + vec3(1.9, -2.3, 0.7)),
          fbm2(qTerra * 1.42 + vec3(-3.1, 1.4, 2.5)),
          fbm2(qTerra * 1.42 + vec3(0.8, 2.9, -1.8))
        ) - 0.5;
        vec3 qPlate = qTerra * 1.28 + tWarp * (0.64 + 0.26 * (1.0 - uRigor));
        float plateMacro = fbm3_vol(qPlate);
        float plateMeso = fbm2(qPlate * 2.35 + tWarp * 0.52);
        float continentBase = smoothstep(0.18, 0.82, plateMacro * 0.72 + plateMeso * 0.28);

        float foldFreq = 2.45 + uRigor * 1.55;
        vec3 qFold = qTerra * foldFreq + tWarp * 1.10;
        vec2 ridgePair = ridged3_pair(qFold);
        float ridgeFine = ridgePair.x;
        float ridgeBase = ridgePair.y;
        float foldBelt = smoothstep(0.32, 0.78, fbm2(qTerra * 1.85 - tWarp * 0.65));
        float orogeny = pow(clamp(ridgeFine, 1e-4, 1.0), 1.95) * (0.35 + 0.65 * foldBelt);

        vec2 cVor = voronoi3D(qTerra * (3.1 + uRigor * 1.7) + tWarp * 0.30, 0.0);
        float craterBowl = smoothstep(0.28, 0.05, cVor.x) * smoothstep(0.14, 0.34, cVor.y - cVor.x);
        float rimDist = (cVor.x - 0.27) * 10.5;
        float craterRim = exp(-rimDist * rimDist) * smoothstep(0.16, 0.38, cVor.y - cVor.x);
        float landEnv = smoothstep(seaThreshold - 0.07, seaThreshold + 0.16, continentBase);
        float craterWeight = mix(0.18, 0.78, dryness) * (0.55 + 0.45 * uRigor) * landEnv;
        float craterDelta = (craterRim * 0.18 - craterBowl * 0.15) * craterWeight;

        float microDetail = fbm2(qFold * 2.4) - 0.5;
        float elev = clamp(
          continentBase * 0.74 +
          orogeny * 0.32 * landEnv +
          craterDelta +
          microDetail * 0.06 * landEnv,
          0.0,
          1.0
        );
        float ocean = 1.0 - smoothstep(seaThreshold - 0.010, seaThreshold + 0.016, elev);
        float heightAboveSea = clamp((elev - seaThreshold) / max(1.0 - seaThreshold, 0.18), 0.0, 1.0);

        vec3 nLocal = normalize(q);
        vec3 nPertLocal = nLocal;
        float reliefGrad = 0.5;
        if (ocean < 0.99) {
          float eps = 0.016;
          float hCenter = continentBase * 0.55 + orogeny * 0.35 + craterDelta * 0.85 + microDetail * 0.08;
          vec3 qSunStep = qTerra + lLocal * 0.028;
          float plateSun = fbm2(qSunStep * 1.28 + tWarp * 0.64);
          float ridgeSun = ridged3_fast(qSunStep * foldFreq + tWarp * 1.10);
          float hSun = plateSun * 0.55 + pow(clamp(ridgeSun, 1e-4, 1.0), 1.95) * (0.35 + 0.65 * foldBelt) * 0.35;
          reliefGrad = clamp((hCenter - hSun) * 4.2 + 0.52, 0.0, 1.0);

          vec3 gradR = vec3(0.0);
          if (detailLod > 0.08) {
            float rx = ridged3_fast((qTerra + vec3(eps, 0.0, 0.0)) * foldFreq + tWarp * 1.10);
            float ry = ridged3_fast((qTerra + vec3(0.0, eps, 0.0)) * foldFreq + tWarp * 1.10);
            float rz = ridged3_fast((qTerra + vec3(0.0, 0.0, eps)) * foldFreq + tWarp * 1.10);
            gradR = vec3(ridgeBase - rx, ridgeBase - ry, ridgeBase - rz) / eps;
          }
          vec3 craterCell = fract(qTerra * (3.1 + uRigor * 1.7) + tWarp * 0.30) - 0.5;
          vec3 craterGrad = (cVor.x < 0.36 && craterWeight > 0.05)
            ? normalize(craterCell + vec3(1e-4)) * (craterRim - craterBowl) * 3.2
            : vec3(0.0);
          vec3 totalGrad = gradR * (0.45 + 0.55 * foldBelt) + craterGrad;
          nPertLocal = normalize(nLocal + (totalGrad - nLocal * dot(nLocal, totalGrad)) * (0.075 + 0.065 * detailLod));
        }

        float slope = clamp(1.0 - dot(nPertLocal, nLocal), 0.0, 1.0);
        float shallow = smoothstep(seaThreshold - 0.085, seaThreshold, elev) * ocean;
        float coastFoam = smoothstep(seaThreshold - 0.018, seaThreshold - 0.002, elev) * ocean;
        vec3 abyssalBlue = vec3(0.016, 0.048, 0.108);
        vec3 seaDeep = mix(abyssalBlue, uDeep * 0.32 + abyssalBlue * 0.58, 0.55);
        vec3 lagoonCol = mix(vec3(0.05, 0.24, 0.36), uColour * 0.46 + vec3(0.04, 0.16, 0.24), 0.48);
        vec3 seaCol = mix(seaDeep, lagoonCol, shallow * 0.82) + mix(uInk, uColour, 0.35) * coastFoam * 0.14;

        vec3 mineralWarm = mix(vec3(0.46, 0.48, 0.52), vec3(0.76, 0.54, 0.36), uWarmth);
        vec3 lowlandCol = mix(uDeep * 0.62, mix(uColour * 0.78, mineralWarm * 0.72, 0.32), 0.68);
        vec3 plateauCol = mix(uColour * 0.88, mineralWarm * 0.86, 0.26 + 0.18 * dryness);
        vec3 scarpBasalt = mix(uDeep * 0.36, vec3(0.12, 0.11, 0.13), 0.42);
        vec3 peakGranite = mix(uColour * 0.96, mix(uInk, mineralWarm, 0.35), 0.42);

        vec3 rockCol = mix(lowlandCol, plateauCol, smoothstep(0.06, 0.42, heightAboveSea));
        rockCol = mix(rockCol, peakGranite, smoothstep(0.45, 0.86, heightAboveSea));
        rockCol = mix(rockCol, scarpBasalt, clamp(slope * 2.4 + craterBowl * 0.65, 0.0, 0.78));

        float latAbs = abs(nLocal.y);
        float coldness = clamp(1.0 - uWarmth * 0.82 - dryness * 0.38, 0.0, 1.0);
        float polarLatEdge = mix(0.92, 0.64, coldness);
        float polarIce = smoothstep(polarLatEdge - 0.08, polarLatEdge + 0.06, latAbs + (plateMeso - 0.5) * 0.14) *
          smoothstep(0.08, 0.32, coldness);
        float alpineSnow = (1.0 - ocean) *
          smoothstep(0.76, 0.94, heightAboveSea + latAbs * 0.24) *
          smoothstep(0.22, 0.68, coldness) *
          smoothstep(0.58, 0.16, slope);
        float iceMask = clamp(max(polarIce, alpineSnow), 0.0, 1.0);
        vec3 iceAlbedo = mix(uInk, vec3(0.94, 0.97, 1.0), 0.62);
        vec3 surfaceAlbedo = mix(rockCol, seaCol, ocean);
        surfaceAlbedo = mix(surfaceAlbedo, iceAlbedo, iceMask * 0.88);

        float coriolis = nLocal.y * (1.5 + uEnergy * 0.9);
        vec3 qCloud = rotY(q, -uTime * (0.0085 + 0.0055 * uEnergy) + sin(coriolis * 3.14159) * 0.28);
        vec3 cWarp = vec3(
          fbm2(qCloud * 2.3 + vec3(uShade * 13.0, 0.0, uTime * 0.006)),
          fbm2(qCloud * 2.3 + vec3(0.0, uShade * 19.0, -uTime * 0.006)),
          0.0
        ) - 0.5;
        float cRaw = fbm3_vol(qCloud * 3.5 + cWarp * 1.15);
        float cSun = fbm2((qCloud + lLocal * 0.055) * 3.5 + cWarp * 1.15);
        float cShadowSample = fbm2((qCloud - lLocal * 0.042) * 3.5 + cWarp * 1.15);
        float cloudGrad = clamp((cRaw - cSun) * 2.8 + 0.52, 0.0, 1.0);
        float cloudThresh = mix(0.54, 0.68, dryness);
        float cloudWisp = smoothstep(cloudThresh, cloudThresh + 0.24, cRaw) * mix(0.82, 0.30, dryness);
        float cloudShadow = 1.0 - smoothstep(cloudThresh - 0.02, cloudThresh + 0.20, cShadowSample) * mix(0.48, 0.16, dryness);
        surfaceAlbedo *= cloudShadow;
        vec3 cloudTopCol = mix(mix(uColour * 0.85, uInk, 0.65), mix(uInk, sunSpectral, 0.32), 0.45 + 0.55 * cloudGrad);

        float horizonShadow = smoothstep(-0.10, 0.14, ndotl) * pow(clamp((ndotl + 0.08) / 1.08, 1e-4, 1.0), 1.16);
        float terminatorBoost = mix(0.55, 1.15, smoothstep(0.55, 0.02, abs(ndotl)));
        float reliefFactor = mix(1.0, mix(0.32, 1.46, reliefGrad), (1.0 - ocean) * terminatorBoost);
        float diffRock = orenNayar(nPertLocal, vLocal, lLocal, 0.68) * horizonShadow * reliefFactor;
        float diffSea = pow(clamp((ndotl + 0.06) / 1.06, 1e-4, 1.0), 1.22) * smoothstep(-0.06, 0.10, ndotl);
        float diffCloud = pow(clamp((ndotl + 0.10) / 1.10, 1e-4, 1.0), 1.12) * smoothstep(-0.12, 0.12, ndotl) * mix(0.68, 1.24, cloudGrad);

        vec3 litSurface = surfaceAlbedo * (0.0004 + 1.66 * mix(diffRock, diffSea, ocean) * localSun);
        vec3 litClouds = cloudTopCol * (0.0004 + 1.62 * diffCloud * localSun);
        vec3 combinedLit = mix(litSurface, litClouds, cloudWisp);

        vec3 hLocal = normalize(lLocal + vLocal);
        float waterMask = ocean * (1.0 - iceMask * 0.9) * (1.0 - cloudWisp * 0.82);
        float specCore = pow(max(dot(mix(nPertLocal, nLocal, 0.72), hLocal), 1e-4), 46.0);
        float specBroad = pow(max(dot(nLocal, hLocal), 1e-4), 14.0) * 0.22;
        float spec = (specCore + specBroad) * mix(0.05, 0.98, waterMask) * max(ndotl, 0.0);

        float volcanicDrive = clamp((uEnergy * 0.68 + dryness * 0.58 - 0.50) * 1.75, 0.0, 1.0);
        float faultFissure = pow(clamp(1.0 - ridgeFine, 1e-4, 1.0), 9.0) * smoothstep(0.45, 0.82, foldBelt) * (1.0 - ocean) * (1.0 - iceMask);
        float nightMask = smoothstep(0.38, -0.18, ndotl) * (1.0 - cloudWisp * 0.75);
        vec3 lavaCol = mix(vec3(0.95, 0.18, 0.02), vec3(1.0, 0.76, 0.22), smoothstep(0.35, 0.85, faultFissure));
        vec3 lavaGlow = lavaCol * faultFissure * volcanicDrive * (0.18 + 1.45 * nightMask);

        vec3 albedo = mix(surfaceAlbedo, cloudTopCol, cloudWisp);
        sphereCol = combinedLit + localSun * spec * 0.82 + lavaGlow;
        float atmoRimWeight = mix(1.38, 2.08, ocean);
        sphereCol +=
          evalPetrovaSurfaceLight(N, V, nPertLocal, nLocal, vLocal, cu, cv, cw, eqPitch, tiltZ, spin, ocean, cloudWisp, albedo, uPetrovaContactA) +
          evalPetrovaSurfaceLight(N, V, nPertLocal, nLocal, vLocal, cu, cv, cw, eqPitch, tiltZ, spin, ocean, cloudWisp, albedo, uPetrovaContactB);

        sphereAlpha = 1.0 - smoothstep(1.0 - limbAa * 0.92, 1.0 + limbAa * 0.48, dPerp);
        sphereCol = applyPlanetSurfaceStatesAndAtmo(
          sphereCol, N, V, q, ndotl, ndotv, fresnel, daySide, atmoRimWeight, 1.0,
          dPerp, detailLod, vividPlanetHue, sunSpectral, atmo,
          airglowMix, holdLightMix, queuedMix, dreamMix, errorMix,
          0.26 + 0.92 * fresnel, 0.08 + 0.38 * fresnel
        );
      }

      vec4 outPix = finalizePlanetNoRing(
        p, r2d, dPerp, limbAa, detailLod, hitSphere, sphereCol, sphereAlpha,
        atmo, stormState, vividPlanetHue, sunSpectral, airglowMix, holdMix
      );
      float a = outPix.a * uFade;
      if (a < 0.003) discard;
      gl_FragColor = vec4(outPix.rgb * a, a);
    }
  `;

  const BODY_MOON_FRAGMENT = `${GLSL_BODY_UNIFORMS}${GLSL_BODY_RIDGED_FAST}
    void main() {
      vec2 p = (vUv * 2.0 - 1.0) * 1.6;
      float r2d = length(p);
      if (r2d > 1.05) discard;

      vec3 cw = normalize(uViewDir);
      vec3 cu = normalize(uCamRight - cw * dot(uCamRight, cw));
      vec3 cv = normalize(uCamUp - cw * dot(uCamUp, cw));

      /* Archetype 4: Airless Tidally-Locked Cratered Moon / Natural Satellite */
      vec3 ro = -cw * 6.0;
      vec3 rd = normalize(cw * 6.0 + cu * p.x + cv * p.y);
      float b = dot(ro, rd);
      float c = dot(ro, ro) - 1.0;
      float disc = b * b - c;
      float dPerp = sqrt(max(0.0, dot(ro, ro) - b * b));
      float limbAa = max(length(vec2(dFdx(dPerp), dFdy(dPerp))), max(fwidth(dPerp) * 0.7071, 0.004));
      float detailLod = 1.0 - smoothstep(0.014, 0.055, limbAa);
      if (dPerp > 1.0 + limbAa * 0.50) discard;

      float tSphere = -b - sqrt(max(disc, 0.0));
      vec3 sp = ro + rd * tSphere;
      vec3 N = normalize(sp);
      vec3 V = -rd;
      vec3 L = length(uSunDir) > 1e-3 ? normalize(uSunDir) : normalize(vec3(-0.64, 0.48, 0.60));

      /* Tidally locked to orbital phase uTilt so surface craters never shimmer at small pixel sizes */
      vec3 q = rotY(sp, -uTilt);
      vec3 lLocal = rotY(L, -uTilt);
      vec3 vLocal = rotY(V, -uTilt);
      vec3 nLocal = normalize(q);

      float mare = smoothstep(0.40, 0.68, fbm2(q * 1.85 + vec3(uShade * 3.1)));
      vec3 qCrater = q * 3.1 + vec3(uRigor * 2.3);
      float craterField = ridged3_fast(qCrater);
      float rim = smoothstep(0.56, 0.85, craterField);
      vec3 highlandCol = mix(vec3(0.80, 0.82, 0.86), uColour, 0.24);
      vec3 mareCol = mix(vec3(0.36, 0.39, 0.45), uDeep, 0.28);
      vec3 albedo = mix(highlandCol, mareCol, mare * 0.72) * (0.86 + 0.22 * rim);

      vec3 gradM = vec3(0.0);
      if (detailLod > 0.08) {
        float eps = 0.035;
        float c0 = 1.0 - abs(noise3(qCrater) * 2.0 - 1.0);
        float cx = 1.0 - abs(noise3(qCrater + vec3(eps * 3.1, 0.0, 0.0)) * 2.0 - 1.0);
        float cy = 1.0 - abs(noise3(qCrater + vec3(0.0, eps * 3.1, 0.0)) * 2.0 - 1.0);
        float cz = 1.0 - abs(noise3(qCrater + vec3(0.0, 0.0, eps * 3.1)) * 2.0 - 1.0);
        gradM = vec3(c0 - cx, c0 - cy, c0 - cz) / eps;
      }
      vec3 nPert = normalize(nLocal + (gradM - nLocal * dot(nLocal, gradM)) * (0.025 + 0.030 * detailLod));

      float ndotl = dot(N, L);
      float ndotv = max(dot(N, V), 0.0);
      float diff = orenNayar(nPert, vLocal, lLocal, 0.84) * pow(clamp((ndotl + 0.08) / 1.08, 0.0, 1.0), 1.25) * smoothstep(-0.10, 0.08, ndotl);
      vec3 sunBase = mix(uInk, uSunColour, 0.58);
      vec3 eclipseTint = mix(vec3(0.75, 0.22, 0.08) * 0.16, vec3(1.0), smoothstep(0.10, 0.85, uEclipse));
      vec3 moonSun = sunBase * eclipseTint * max(uEclipse, 0.08);
      float moonFresnel = pow(1.0 - ndotv, 2.4);
      float moonDaySide = smoothstep(-0.04, 0.42, ndotl);
      vec3 moonRim = mix(albedo, vec3(1.0, 0.94, 0.82), 0.62) * moonSun * moonFresnel * moonDaySide * 1.85;
      vec3 planetShine = uColour * 0.006 * (0.4 + 0.6 * (1.0 - max(ndotl, 0.0)));
      vec3 moonHdr = albedo * (planetShine + 1.72 * diff * moonSun) + moonRim;
      vec3 col = aces(moonHdr * 0.96);
      float alpha = 1.0 - smoothstep(1.0 - limbAa * 0.90, 1.0 + limbAa * 0.50, dPerp);

      float a = alpha * uFade;
      if (a < 0.003) discard;
      gl_FragColor = vec4(col * a, a);
    }
  `;

  function bodyFragmentForType(bodyType) {
    if (bodyType === 0) return BODY_STAR_FRAGMENT;
    if (bodyType === 1) return BODY_RINGED_FRAGMENT;
    if (bodyType === 2) return BODY_GAS_FRAGMENT;
    if (bodyType === 3) return BODY_ROCKY_FRAGMENT;
    return BODY_MOON_FRAGMENT;
  }

  function buildOrrery(THREE, field, existingCanvas, existingContext) {
    const canvas = existingCanvas || document.createElement("canvas");
    canvas.className = "orrery";
    canvas.setAttribute("aria-hidden", "true");
    const rendererOpts = {
      canvas,
      antialias: false,
      stencil: false,
      alpha: true,
      powerPreference: "high-performance",
    };
    if (existingContext) rendererOpts.context = existingContext;
    const renderer = new THREE.WebGLRenderer(rendererOpts);
    field.prepend(canvas);
    renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1.5));
    renderer.setClearColor(0x000000, 0);
    const scene = new THREE.Scene();
    const camera = new THREE.PerspectiveCamera(30, 1, 0.05, 800);
    const veil = (
      vertexShader,
      fragmentShader,
      uniforms,
      depthTest = false,
      side = THREE.FrontSide,
    ) =>
      new THREE.ShaderMaterial({
        vertexShader,
        fragmentShader,
        uniforms,
        transparent: true,
        premultipliedAlpha: true,
        depthTest,
        depthWrite: depthTest,
        side,
        blending: THREE.NormalBlending,
      });
    const colourOf = (hue, saturation, lightness) =>
      new THREE.Color().setHSL(
        (((hue % 360) + 360) % 360) / 360,
        saturation,
        lightness,
        THREE.LinearSRGBColorSpace,
      );
    const hueOf = (star) => readOrbit(star, "--sigil-hue") ?? 42;
    const lerp = (from, to, rate) => from + (to - from) * rate;

    /** The cosmos ink (`--ink`): every line of the sky is drawn in it. */
    const ink = { value: new THREE.Color(0.91, 0.92, 0.97) };
    const inkStyle = getComputedStyle(field).getPropertyValue("--ink").trim();
    if (inkStyle) ink.value.setStyle(inkStyle, THREE.LinearSRGBColorSpace);
    const ACCENT_LIGHTNESS = 0.76;

    /* Hardware-filtered 3D Value Noise LUT (256x256 RGBA8: R = slice z, G = slice z+1 at offset 37, 239).
     * Uses fast 32-bit Mulberry32 (`Math.imul`) so 65,536 texels build in < 1 ms without BigInt overhead. */
    const noiseData = new Uint8Array(256 * 256 * 4);
    let noiseState = 0x9e3779b9;
    const nextNoiseByte = () => {
      noiseState = (noiseState + 0x6d2b79f5) | 0;
      let t = Math.imul(noiseState ^ (noiseState >>> 15), 1 | noiseState);
      t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
      return ((t ^ (t >>> 14)) >>> 24) & 255;
    };
    for (let i = 0; i < 256 * 256; i += 1) {
      noiseData[i * 4] = nextNoiseByte();
      noiseData[i * 4 + 2] = nextNoiseByte();
      noiseData[i * 4 + 3] = 255;
    }
    for (let y = 0; y < 256; y += 1) {
      const y2 = (y + 239) & 255;
      for (let x = 0; x < 256; x += 1) {
        const x2 = (x + 37) & 255;
        noiseData[(y * 256 + x) * 4 + 1] = noiseData[(y2 * 256 + x2) * 4];
      }
    }
    const noiseTex =
      typeof THREE.DataTexture === "function"
        ? new THREE.DataTexture(noiseData, 256, 256, THREE.RGBAFormat)
        : null;
    if (noiseTex) {
      noiseTex.wrapS = THREE.RepeatWrapping;
      noiseTex.wrapT = THREE.RepeatWrapping;
      noiseTex.minFilter = THREE.LinearFilter;
      noiseTex.magFilter = THREE.LinearFilter;
      noiseTex.generateMipmaps = false;
      noiseTex.needsUpdate = true;
    }

    const orreryGroup = new THREE.Group();
    scene.add(orreryGroup);
    const bodiesGroup = new THREE.Group();
    orreryGroup.add(bodiesGroup);

    const skyUniforms = {
      uNoiseTex: { value: noiseTex },
      uSkyCacheTex: { value: null },
      uUseSkyCache: { value: 0 },
      uCamPos: { value: new THREE.Vector3(0, 12, 16) },
      uCamForward: { value: new THREE.Vector3(0, -0.6, -0.8) },
      uCamRight: { value: new THREE.Vector3(1, 0, 0) },
      uCamUp: { value: new THREE.Vector3(0, 0.8, -0.6) },
      uTanHalfFov: { value: Math.tan((camera.fov * Math.PI) / 360) },
      uAspect: { value: 1 },
      uViewShift: { value: new THREE.Vector2(0, 0) },
      uSunPos: { value: new THREE.Vector3(0, 0, 0) },
      uSunColour: { value: colourOf(42, 0.78, 0.76) },
      uInk: ink,
      uTime: { value: 0 },
      uFade: { value: 0 },
      uIntro: { value: 0 },
    };
    const skyBackdrop = new THREE.Mesh(
      new THREE.PlaneGeometry(2, 2),
      veil(SKY_VERTEX, SKY_FRAGMENT, skyUniforms, false),
    );
    skyBackdrop.frustumCulled = false;
    skyBackdrop.renderOrder = 0;
    skyBackdrop.userData = { isSkyBackdrop: true };
    orreryGroup.add(skyBackdrop);

    const hitMaterial = new THREE.MeshBasicMaterial({
      transparent: true,
      opacity: 0,
      depthWrite: false,
    });

    const canCacheSky =
      typeof renderer.setRenderTarget === "function" &&
      typeof renderer.getContext === "function" &&
      typeof THREE.WebGLRenderTarget === "function";
    let skyCacheTarget = null;
    let skyCacheScene = null;
    if (canCacheSky) {
      skyCacheTarget = new THREE.WebGLRenderTarget(1, 1, {
        minFilter: THREE.LinearFilter,
        magFilter: THREE.LinearFilter,
        format: THREE.RGBAFormat,
        depthBuffer: false,
        stencilBuffer: false,
      });
      skyCacheScene = new THREE.Scene();
      const skyCacheMesh = new THREE.Mesh(skyBackdrop.geometry, skyBackdrop.material);
      skyCacheMesh.frustumCulled = false;
      skyCacheScene.add(skyCacheMesh);
    }
    let lastSkyCacheStamp = -1e9;
    let lastSkyCacheKey = "";

    const coronaUniforms = {
      uFade: { value: 0 },
      uTime: { value: 0 },
      uSpikes: { value: 16 },
      uColour: { value: colourOf(42, 0.4, 0.76) },
    };
    const corona = new THREE.Mesh(
      new THREE.PlaneGeometry(1, 1),
      veil(CORONA_VERTEX, CORONA_FRAGMENT, coronaUniforms),
    );
    corona.renderOrder = 2;
    corona.visible = false;
    orreryGroup.add(corona);

    const COUNCIL_HEIGHT = 1.4;

    const haloUniforms = { uTime: { value: 0 }, uFade: { value: 0 }, uFocal: { value: 1 } };
    const sharedSphereGeo = new THREE.SphereGeometry(1, 10, 8);
    const sharedImpostorGeo = (() => {
      const segments = 24;
      const rVert = 1.6 / Math.cos(Math.PI / segments);
      const positions = new Float32Array((segments + 1) * 3);
      const uvs = new Float32Array((segments + 1) * 2);
      const indices = [];
      positions[0] = 0;
      positions[1] = 0;
      positions[2] = 0;
      uvs[0] = 0.5;
      uvs[1] = 0.5;
      for (let i = 0; i < segments; i += 1) {
        const theta = (i / segments) * Math.PI * 2;
        const x = Math.cos(theta) * rVert;
        const y = Math.sin(theta) * rVert;
        const vIdx = i + 1;
        positions[vIdx * 3] = x;
        positions[vIdx * 3 + 1] = y;
        positions[vIdx * 3 + 2] = 0;
        uvs[vIdx * 2] = x / 3.2 + 0.5;
        uvs[vIdx * 2 + 1] = y / 3.2 + 0.5;
        indices.push(0, vIdx, ((i + 1) % segments) + 1);
      }
      const geo = new THREE.BufferGeometry();
      geo.setAttribute("position", new THREE.BufferAttribute(positions, 3));
      geo.setAttribute("uv", new THREE.BufferAttribute(uvs, 2));
      geo.setIndex(indices);
      return geo;
    })();
    const sharedPetrovaGeo = new THREE.PlaneGeometry(1, 2, 72, 1);
    const sharedRockGeo = (() => {
      const t = (1 + Math.sqrt(5)) * 0.5;
      const baseVerts = [
        [-1,  t,  0], [ 1,  t,  0], [-1, -t,  0], [ 1, -t,  0],
        [ 0, -1,  t], [ 0,  1,  t], [ 0, -1, -t], [ 0,  1, -t],
        [ t,  0, -1], [ t,  0,  1], [-t,  0, -1], [-t,  0,  1],
      ].map(([x, y, z]) => {
        const l = Math.hypot(x, y, z);
        return [x / l, y / l, z / l];
      });
      let faces = [
        0, 11, 5,  0, 5, 1,   0, 1, 7,   0, 7, 10,  0, 10, 11,
        1, 5, 9,   5, 11, 4,  11, 10, 2, 10, 7, 6,  7, 1, 8,
        3, 9, 4,   3, 4, 2,   3, 2, 6,   3, 6, 8,   3, 8, 9,
        4, 9, 5,   2, 4, 11,  6, 2, 10,  8, 6, 7,   9, 8, 1,
      ];
      for (let sub = 0; sub < 2; sub += 1) {
        const midCache = new Map();
        const getMid = (i1, i2) => {
          const key = i1 < i2 ? `${i1}_${i2}` : `${i2}_${i1}`;
          if (midCache.has(key)) return midCache.get(key);
          const v1 = baseVerts[i1];
          const v2 = baseVerts[i2];
          const mx = v1[0] + v2[0];
          const my = v1[1] + v2[1];
          const mz = v1[2] + v2[2];
          const ml = Math.hypot(mx, my, mz);
          const idx = baseVerts.length;
          baseVerts.push([mx / ml, my / ml, mz / ml]);
          midCache.set(key, idx);
          return idx;
        };
        const nextFaces = [];
        for (let f = 0; f < faces.length; f += 3) {
          const a = faces[f];
          const b = faces[f + 1];
          const c = faces[f + 2];
          const ab = getMid(a, b);
          const bc = getMid(b, c);
          const ca = getMid(c, a);
          nextFaces.push(a, ab, ca, b, bc, ab, c, ca, bc, ab, bc, ca);
        }
        faces = nextFaces;
      }
      const vCount = baseVerts.length;
      const verts = new Float32Array(vCount * 3);
      const norms = new Float32Array(vCount * 3);
      for (let i = 0; i < vCount; i += 1) {
        const [nx, ny, nz] = baseVerts[i];
        /* Compact polyhedral boulder facets (chunky rock relief without cigar elongation) */
        const facetA = 0.08 * Math.sin(nx * 3.1 + ny * 2.7 - 0.5) * Math.cos(nz * 3.3 + 0.4);
        const facetB = 0.06 * Math.cos(ny * 3.8 - nz * 3.1 + nx * 2.2);
        const facetC = 0.04 * Math.sin(nz * 4.6 - nx * 3.5 + ny * 1.9);
        const disp = Math.max(0.84, Math.min(1.14, 1.0 + facetA + facetB + facetC));
        verts[i * 3] = nx * disp;
        verts[i * 3 + 1] = ny * disp;
        verts[i * 3 + 2] = nz * disp;
      }
      for (let f = 0; f < faces.length; f += 3) {
        const i0 = faces[f] * 3;
        const i1 = faces[f + 1] * 3;
        const i2 = faces[f + 2] * 3;
        const ux = verts[i1] - verts[i0];
        const uy = verts[i1 + 1] - verts[i0 + 1];
        const uz = verts[i1 + 2] - verts[i0 + 2];
        const vx = verts[i2] - verts[i0];
        const vy = verts[i2 + 1] - verts[i0 + 1];
        const vz = verts[i2 + 2] - verts[i0 + 2];
        const fnx = uy * vz - uz * vy;
        const fny = uz * vx - ux * vz;
        const fnz = ux * vy - uy * vx;
        norms[i0] += fnx;
        norms[i0 + 1] += fny;
        norms[i0 + 2] += fnz;
        norms[i1] += fnx;
        norms[i1 + 1] += fny;
        norms[i1 + 2] += fnz;
        norms[i2] += fnx;
        norms[i2 + 1] += fny;
        norms[i2 + 2] += fnz;
      }
      for (let i = 0; i < vCount; i += 1) {
        const j = i * 3;
        const nl = Math.hypot(norms[j], norms[j + 1], norms[j + 2]) || 1;
        norms[j] /= nl;
        norms[j + 1] /= nl;
        norms[j + 2] /= nl;
      }
      const geo = new THREE.BufferGeometry();
      geo.setAttribute("position", new THREE.BufferAttribute(verts, 3));
      geo.setAttribute("normal", new THREE.BufferAttribute(norms, 3));
      geo.setIndex(faces);
      return geo;
    })();

    const planetUniformArray = Array.from({ length: MAX_PLANETS }, () => new THREE.Vector4(0, 0, 0, 0));
    const planetDirAngleArray = Array.from({ length: MAX_PLANETS }, () => new THREE.Vector4(1, 0, 0, 0));
    const planetLitArray = new Float32Array(MAX_PLANETS);
    const discUniforms = {
      uNoiseTex: { value: noiseTex },
      uPlanets: { value: planetUniformArray },
      uPlanetDirAngle: { value: planetDirAngleArray },
      uPlanetLit: { value: planetLitArray },
      uPlanetCount: { value: 0 },
      uInnerRadius: { value: 2.6 },
      uOuterRadius: { value: 5.5 },
      uStarColor: { value: colourOf(42, 0.78, 0.68) },
      uInk: ink,
      uClock: { value: 0 },
      uTime: { value: 0 },
      uFade: { value: 0 },
    };
    const dustDisc = new THREE.Mesh(
      new THREE.RingGeometry(0.024, 0.5, 64, 1),
      veil(DISC_VERTEX, DISC_FRAGMENT, discUniforms, false, THREE.FrontSide),
    );
    dustDisc.rotation.x = -Math.PI / 2;
    dustDisc.frustumCulled = false;
    dustDisc.renderOrder = 1;
    dustDisc.userData = { isDustDisc: true };
    orreryGroup.add(dustDisc);

    const ASTEROID_COUNT = 400;
    const DEBRIS_COUNT = 2400;
    const BASE_OMEGA = (Math.PI * 2) / 600;
    const asteroidUniforms = {
      uClock: { value: 0 },
      uTime: { value: 0 },
      uBaseOmega: { value: BASE_OMEGA },
      uFocal: { value: 1 },
      uPlanets: { value: planetUniformArray },
      uPlanetDirAngle: { value: planetDirAngleArray },
      uPlanetCount: { value: 0 },
      uStarColor: { value: colourOf(42, 0.78, 0.68) },
      uInk: ink,
      uFade: { value: 0 },
    };
    const debrisUniforms = {
      uClock: { value: 0 },
      uBaseOmega: { value: BASE_OMEGA },
      uFocal: { value: 1 },
      uPlanets: { value: planetUniformArray },
      uPlanetDirAngle: { value: planetDirAngleArray },
      uPlanetCount: { value: 0 },
      uStarColor: { value: colourOf(42, 0.78, 0.68) },
      uInk: ink,
      uFade: { value: 0 },
    };
    let asteroidBelt = null;
    let debrisBelt = null;

    const petrovaGroup = new THREE.Group();
    petrovaGroup.renderOrder = 920;
    orreryGroup.add(petrovaGroup);
    const MAX_PETROVA_ARCS = 6;
    const petrovaArcs = [];
    for (let i = 0; i < MAX_PETROVA_ARCS; i += 1) {
      const pUniforms = {
        uStart: { value: new THREE.Vector3() },
        uControl: { value: new THREE.Vector3() },
        uEnd: { value: new THREE.Vector3() },
        uCamPos: { value: new THREE.Vector3() },
        uWidth: { value: 0.34 },
        uArcLen: { value: 2.5 },
        uColA: { value: colourOf(200, 0.65, 0.68) },
        uColB: { value: colourOf(42, 0.65, 0.68) },
        uInk: ink,
        uTime: { value: 0 },
        uActivity: { value: 0 },
        uSeed: { value: i * 1.618 },
        uFade: { value: 0 },
        uInbound: { value: 0 },
        uHead: { value: 0 },
        uTail: { value: 0 },
      };
      const arcMesh = new THREE.Mesh(
        sharedPetrovaGeo,
        veil(PETROVA_VERTEX, PETROVA_FRAGMENT, pUniforms, false, THREE.DoubleSide),
      );
      arcMesh.frustumCulled = false;
      arcMesh.renderOrder = 920;
      arcMesh.visible = false;
      arcMesh.userData = { isPetrovaArc: true, arcIndex: i };
      petrovaGroup.add(arcMesh);
      petrovaArcs.push({
        mesh: arcMesh,
        uniforms: pUniforms,
        pairKey: "",
        idA: "",
        idB: "",
        sign: 1,
        isDesired: false,
        inbound: 0,
        head: 0,
        tail: 0,
        fade: 0,
      });
    }

    let rings = [];
    let halos = null;
    let haloStars = [];
    let ringKey = "";
    let crewKey = "";
    let sceneManifest = { rings: [], agents: [], circles: [], whispers: [] };
    const bodiesById = new Map();
    let hoveredAgentId = null;
    let hoveredCircleId = null;
    let circlePreviewMembers = null;
    let councilPreviewMembers = null;
    let petrovaMix = 0;
    let sunPetrovaMix = 0;
    const lastSunContactDir = { x: 1, y: 0 };
    let lastPetrovaKey = "";
    let lastPetrovaPairs = [];
    let genesisState = null;
    let genesisPreviewBody = null;
    let wasPreviewViewport = false;

    function disposeTree(group) {
      while (group.children.length > 0) {
        const child = group.children[0];
        group.remove(child);
        if (child.children && child.children.length > 0) {
          disposeTree(child);
        }
        if (
          child.geometry &&
          child.geometry !== sharedSphereGeo &&
          child.geometry !== sharedImpostorGeo &&
          child.geometry !== sharedPetrovaGeo &&
          child.geometry !== sharedRockGeo
        ) {
          child.geometry.dispose();
        }
        if (child.material && child.material !== hitMaterial && typeof child.material.dispose === "function") {
          child.material.dispose();
        }
      }
    }

    function populateMoons(moonsGroup, moonMeshes, shape, worldRadius, hasRing, hue, deepCol, energy) {
      const moonList = shape.bodyType === 0 ? [] : shape.moons;
      const baseOmega = 0.088 + (energy ?? 0.5) * 0.032;
      moonList.forEach((m, idx) => {
        const mUniforms = {
          uNoiseTex: { value: noiseTex },
          uMaxR: { value: 1.05 },
          uBodyType: { value: 4 },
          uHoop: { value: 0 },
          uColour: { value: colourOf(hue, 0.22, 0.82) },
          uDeep: { value: deepCol },
          uInk: ink,
          uSunDir: { value: new THREE.Vector3(-0.64, 0.48, 0.6) },
          uSunColour: { value: skyUniforms.uSunColour.value.clone() },
          uEclipse: { value: 1 },
          uViewDir: { value: new THREE.Vector3(0, 0, -1) },
          uCamRight: { value: new THREE.Vector3(1, 0, 0) },
          uCamUp: { value: new THREE.Vector3(0, 1, 0) },
          uTime: { value: 0 },
          uSpinPhase: { value: 0.001 },
          uWarmth: { value: 0.5 },
          uEnergy: { value: 0.3 },
          uRigor: { value: 0.55 + idx * 0.25 },
          uShade: { value: 0.45 + idx * 0.22 },
          uTilt: { value: m.angle },
          uStateMix: { value: new THREE.Vector4(0, 0, 0, 0) },
          uAuxMix: { value: new THREE.Vector4(0, 0, 0, 0) },
          uPetrovaContactA: { value: new THREE.Vector4(0, 0, 0, 0) },
          uPetrovaContactB: { value: new THREE.Vector4(0, 0, 0, 0) },
          uFade: { value: 1 },
        };
        const moonMesh = new THREE.Mesh(
          sharedImpostorGeo,
          veil(BODY_VERTEX, BODY_MOON_FRAGMENT, mUniforms, false, THREE.FrontSide),
        );
        const moonScale = worldRadius * 0.115 * (m.size / 2.8);
        moonMesh.scale.setScalar(moonScale);
        moonMesh.renderOrder = 6;
        moonsGroup.add(moonMesh);
        const radiusRatio = (hasRing ? 1.88 : 1.74) + idx * 0.44;
        moonMeshes.push({
          mesh: moonMesh,
          uniforms: mUniforms,
          meanAnomaly: (m.angle + idx * Math.PI * 0.85) % (Math.PI * 2),
          semiMajor: worldRadius * radiusRatio,
          eccentricity: 0.045 + idx * 0.015,
          inclination: idx === 0 ? 0.035 : -0.055,
          ascNode: m.angle * 1.7 + idx * 2.1,
          /* Kepler's Third Law: omega proportional to a^(-3/2) */
          keplerSpeed: baseOmega * Math.pow(1.74 / radiusRatio, 1.5),
        });
      });
    }

    function applyBodyMorphology(body, spec) {
      const hue = spec.hue ?? body.agent.hue ?? 200;
      const warmth = spec.warmth ?? body.agent.warmth ?? 0.5;
      const energy = spec.energy ?? body.agent.energy ?? 0.5;
      const rigor = spec.rigor ?? body.agent.rigor ?? 0.5;
      const rank = spec.rank || body.agent.rank || "orbiter";
      const morphSeed = spec.morphSeed || spec.seed || body.morphSeed || body.agent.seed || body.id;
      const sat = 0.35 + warmth * 0.5;
      const fillCol = colourOf(hue, sat, 0.64);
      const deepCol = colourOf(hue, sat, 0.32);
      body.agent.hue = hue;
      body.agent.warmth = warmth;
      body.agent.energy = energy;
      body.agent.rigor = rigor;
      body.bodyUniforms.uColour.value = fillCol;
      body.bodyUniforms.uDeep.value = deepCol;
      body.bodyUniforms.uWarmth.value = warmth;
      body.bodyUniforms.uEnergy.value = energy;
      body.bodyUniforms.uRigor.value = rigor;

      if (spec.morphSeed || body.morphSeed !== morphSeed || body.agent.rank !== rank || spec.rigor !== undefined) {
        const shape = sigilShape3D(morphSeed, rank, rigor);
        const tiltRad =
          ((shape.ring ? shape.ring.tilt : shape.bands ? shape.bands.tilt : shape.rockyTilt ?? -18) *
            Math.PI) /
          180;
        const hasRing = shape.bodyType === 1;
        const baseMaxR = shape.bodyType === 0 ? 1.58 : hasRing ? 1.68 : 1.16;
        const prevBodyType = body.bodyUniforms.uBodyType.value;
        body.shape = shape;
        body.tiltRad = tiltRad;
        body.baseMaxR = baseMaxR;
        body.agent.hoop = hasRing;
        body.bodyUniforms.uMaxR.value = baseMaxR;
        body.bodyUniforms.uBodyType.value = shape.bodyType;
        body.bodyUniforms.uHoop.value = hasRing ? 1 : 0;
        body.bodyUniforms.uShade.value = shape.shade;
        body.bodyUniforms.uTilt.value = tiltRad;
        if (prevBodyType !== shape.bodyType && body.impostorMesh) {
          const prevMat = body.impostorMesh.material;
          body.impostorMesh.material = veil(
            BODY_VERTEX,
            bodyFragmentForType(shape.bodyType),
            body.bodyUniforms,
            false,
            THREE.FrontSide,
          );
          if (prevMat && typeof prevMat.dispose === "function") prevMat.dispose();
        }
        body.impostorMesh.scale.setScalar(
          shape.bodyType === 0 ? body.worldRadius * 1.56 : body.worldRadius,
        );
        if (
          body.morphSeed !== morphSeed ||
          body.agent.rank !== rank ||
          body.moonMeshes.length !== shape.moons.length
        ) {
          body.morphSeed = morphSeed;
          body.agent.rank = rank;
          disposeTree(body.moonsGroup);
          body.moonMeshes.length = 0;
          populateMoons(
            body.moonsGroup,
            body.moonMeshes,
            shape,
            body.worldRadius,
            hasRing,
            hue,
            deepCol,
            energy,
          );
        } else {
          body.moonMeshes.forEach((m) => {
            m.uniforms.uColour.value = colourOf(hue, 0.22, 0.82);
            m.uniforms.uDeep.value = deepCol;
          });
        }
      } else {
        body.moonMeshes.forEach((m) => {
          m.uniforms.uColour.value = colourOf(hue, 0.22, 0.82);
          m.uniforms.uDeep.value = deepCol;
        });
      }
    }

    function buildCelestialBody(agent) {
      const morphSeed = agent.seed || agent.id;
      const shape = sigilShape3D(morphSeed, agent.rank, agent.rigor);
      const group = new THREE.Group();
      group.userData = {
        agentId: agent.id,
        isCelestialBody: true,
        rank: agent.rank,
        href: agent.href || `/?agent=${encodeURIComponent(agent.id)}`,
      };
      const worldRadius = (agent.diameter || (agent.rank === "sun" ? 1.4 : 0.72)) * 0.42;
      const sat = 0.35 + (agent.warmth ?? 0.5) * 0.5;
      const fillCol = colourOf(agent.hue, sat, 0.64);
      const deepCol = colourOf(agent.hue, sat, 0.32);
      const eqPitch = 0.26;
      const tiltRad =
        ((shape.ring ? shape.ring.tilt : shape.bands ? shape.bands.tilt : shape.rockyTilt ?? -18) *
          Math.PI) /
        180;
      const hasRing = shape.bodyType === 1;
      const baseMaxR = shape.bodyType === 0 ? 1.58 : hasRing ? 1.68 : 1.16;
      const initCode = stateCodeOf(agent.state);
      const initActive = initCode === 2 || initCode === 3 || initCode === 4 ? 1 : 0;
      const initTool = initCode === 4 ? 1 : 0;
      const initSpeak = initCode === 3 ? 0.56 : 0;
      const initHold = initCode === 7 ? 1 : 0;
      const initQueued = initCode === 1 ? 1 : 0;
      const initDream = initCode === 5 ? 1 : 0;
      const initError = initCode === 6 ? 1 : 0;

      const bodyUniforms = {
        uNoiseTex: { value: noiseTex },
        uMaxR: { value: baseMaxR },
        uBodyType: { value: shape.bodyType },
        uHoop: { value: hasRing ? 1 : 0 },
        uColour: { value: fillCol },
        uDeep: { value: deepCol },
        uInk: ink,
        uSunDir: { value: new THREE.Vector3(-0.64, 0.48, 0.6) },
        uSunColour: { value: skyUniforms.uSunColour.value.clone() },
        uEclipse: { value: 1 },
        uViewDir: { value: new THREE.Vector3(0, 0, -1) },
        uCamRight: { value: new THREE.Vector3(1, 0, 0) },
        uCamUp: { value: new THREE.Vector3(0, 1, 0) },
        uTime: { value: 0 },
        uSpinPhase: { value: 0.001 },
        uWarmth: { value: agent.warmth ?? 0.5 },
        uEnergy: { value: agent.energy ?? 0.5 },
        uRigor: { value: agent.rigor ?? 0.5 },
        uShade: { value: shape.shade },
        uTilt: { value: tiltRad },
        uStateMix: {
          value: new THREE.Vector4(initActive, initTool * 0.68, initSpeak, initHold),
        },
        uAuxMix: {
          value: new THREE.Vector4(initQueued, initDream, initError, 0),
        },
        uPetrovaContactA: { value: new THREE.Vector4(0, 0, 0, 0) },
        uPetrovaContactB: { value: new THREE.Vector4(0, 0, 0, 0) },
        uFade: { value: 1 },
      };

      /* Invisible 3D hit-sphere for accurate Raycaster picking */
      const sphereMesh = new THREE.Mesh(sharedSphereGeo, hitMaterial);
      sphereMesh.scale.setScalar(worldRadius);
      sphereMesh.userData = { agentId: agent.id };
      group.add(sphereMesh);

      /* Camera-facing raymarched impostor disc (infinite mathematical pixel resolution) */
      const impostorMesh = new THREE.Mesh(
        sharedImpostorGeo,
        veil(BODY_VERTEX, bodyFragmentForType(shape.bodyType), bodyUniforms, false, THREE.FrontSide),
      );
      impostorMesh.scale.setScalar(shape.bodyType === 0 ? worldRadius * 1.56 : worldRadius);
      impostorMesh.renderOrder = 5;
      impostorMesh.userData = { agentId: agent.id };
      group.add(impostorMesh);

      const moonsGroup = new THREE.Group();
      const moonMeshes = [];
      populateMoons(
        moonsGroup,
        moonMeshes,
        shape,
        worldRadius,
        hasRing,
        agent.hue,
        deepCol,
        agent.energy,
      );
      group.add(moonsGroup);

      return {
        id: agent.id,
        agent: { ...agent },
        morphSeed,
        shape,
        baseMaxR,
        group,
        sphereMesh,
        impostorMesh,
        bodyUniforms,
        moonsGroup,
        moonMeshes,
        worldRadius,
        eqPitch,
        tiltRad,
        diameter: agent.diameter || (agent.rank === "sun" ? 1.4 : 0.72),
        conjoinMix: 0,
        conjoinVel: 0,
        conjoinGoal: 0,
        presenceMix: 1,
        presenceVel: 0,
        presenceGoal: 1,
        currentScale: agent.rank === "sun" ? 1.44 : 1.32,
        scaleVel: 0,
        scaleGoal: agent.rank === "sun" ? 1.44 : 1.32,
        councilSeat: new THREE.Vector3(),
        orbitalPos: new THREE.Vector3(),
        spinPhase: 0.001,
        stateCode: initCode,
        prevStateCode: initCode,
        activeMix: initActive,
        activeHold: initActive > 0 ? 0.32 : 0,
        toolImpulse: 0,
        toolSustain: initTool,
        toolPulse: initTool * 0.68,
        speakBase: initSpeak,
        speakPulseTarget: 0,
        speakPulse: 0,
        speakGlow: initSpeak,
        holdMix: initHold,
        queuedMix: initQueued,
        dreamMix: initDream,
        errorMix: initError,
        peerDim: 0,
        peerDimGoal: 0,
        councilAdvance: 0,
        councilAdvanceVel: 0,
        councilAdvanceGoal: 0,
        starEl: starOf(agent.id),
      };
    }

    function rebuildAsteroids(ringList) {
      if (asteroidBelt) {
        orreryGroup.remove(asteroidBelt);
        asteroidBelt.geometry.dispose();
        asteroidBelt.material.dispose();
        asteroidBelt = null;
      }
      if (debrisBelt) {
        orreryGroup.remove(debrisBelt);
        debrisBelt.geometry.dispose();
        debrisBelt.material.dispose();
        debrisBelt = null;
      }
      const radii = ringList.map((r) => r.radius || 2.6).filter((r) => r > 0);
      const innerR = radii.length > 0 ? Math.min(...radii) : 2.6;
      const outerR = radii.length > 0 ? Math.max(...radii) : 5.5;
      discUniforms.uInnerRadius.value = innerR;
      discUniforms.uOuterRadius.value = outerR;
      const beltStart = Math.max(2.95, innerR * 0.96);
      const geomInnerR = Math.max(0.85, Math.min(innerR - 0.35, beltStart * 0.50));
      const geomOuterR = Math.max(outerR * 1.65, 7.2);
      if (dustDisc.geometry) dustDisc.geometry.dispose();
      dustDisc.geometry = new THREE.RingGeometry(geomInnerR, geomOuterR, 96, 1);
      dustDisc.scale.set(1, 1, 1);

      const rng = splitMix64(fnv1a64(`belt:${ringKey || "default"}`));
      const sampleBeltRadius = () => {
        const startR = Math.max(2.98, innerR * 0.96);
        const span = Math.max(2.4, outerR * 1.38 - startR);
        const u = Math.pow(rng.unit(), 0.88);
        return startR + u * span;
      };

      const rockGeo = sharedRockGeo.clone();
      const instOrbit = new Float32Array(ASTEROID_COUNT * 4);
      const instSeed = new Float32Array(ASTEROID_COUNT * 4);
      const dummyMat = typeof THREE.Matrix4 === "function" ? new THREE.Matrix4() : null;
      for (let i = 0; i < ASTEROID_COUNT; i += 1) {
        const r = sampleBeltRadius();
        const theta0 = rng.unit() * Math.PI * 2;
        const yOff = rng.signed() * 0.048 * (1 + (r - innerR) * 0.08);
        const uScale = rng.unit();
        const rockScale =
          uScale > 0.86
            ? 0.0180 + 0.0075 * rng.unit()
            : 0.0085 + 0.0095 * Math.pow(uScale / 0.86, 1.6);
        instOrbit.set([r, theta0, yOff, rockScale], i * 4);
        instSeed.set([rng.signed(), rng.signed(), rng.signed(), rng.unit()], i * 4);
      }
      const InstAttr = THREE.InstancedBufferAttribute || THREE.BufferAttribute;
      rockGeo.setAttribute("aOrbit", new InstAttr(instOrbit, 4));
      rockGeo.setAttribute("aSeed", new InstAttr(instSeed, 4));
      asteroidBelt = new THREE.InstancedMesh(
        rockGeo,
        veil(ASTEROID_VERTEX, ASTEROID_FRAGMENT, asteroidUniforms, true, THREE.FrontSide),
        ASTEROID_COUNT,
      );
      if (dummyMat && typeof asteroidBelt.setMatrixAt === "function") {
        for (let i = 0; i < ASTEROID_COUNT; i += 1) {
          asteroidBelt.setMatrixAt(i, dummyMat);
        }
      }
      asteroidBelt.frustumCulled = false;
      asteroidBelt.renderOrder = 3;
      asteroidBelt.userData = { isAsteroidBelt: true };
      orreryGroup.add(asteroidBelt);

      const debGeo = new THREE.BufferGeometry();
      const debPos = new Float32Array(DEBRIS_COUNT * 3);
      const debOrbit = new Float32Array(DEBRIS_COUNT * 4);
      const debSeed = new Float32Array(DEBRIS_COUNT * 2);
      for (let i = 0; i < DEBRIS_COUNT; i += 1) {
        const r = sampleBeltRadius();
        const theta0 = rng.unit() * Math.PI * 2;
        const yOff = rng.signed() * 0.062;
        const pSize = 0.020 + 0.044 * Math.pow(rng.unit(), 2.2);
        debOrbit.set([r, theta0, yOff, pSize], i * 4);
        debSeed.set([rng.unit(), rng.unit()], i * 2);
      }
      debGeo.setAttribute("position", new THREE.BufferAttribute(debPos, 3));
      debGeo.setAttribute("aOrbit", new THREE.BufferAttribute(debOrbit, 4));
      debGeo.setAttribute("aSeed", new THREE.BufferAttribute(debSeed, 2));
      debrisBelt = new THREE.Points(
        debGeo,
        veil(DEBRIS_VERTEX, DEBRIS_FRAGMENT, debrisUniforms, false),
      );
      debrisBelt.frustumCulled = false;
      debrisBelt.renderOrder = 3;
      debrisBelt.userData = { isDebrisBelt: true };
      orreryGroup.add(debrisBelt);
    }

    function rebuildRings(ringList) {
      for (const ring of rings) {
        orreryGroup.remove(ring.mesh);
        ring.mesh.geometry.dispose();
        ring.mesh.material.dispose();
      }
      rings = ringList.map((spec) => {
        const radius = spec.radius || 0;
        const uniforms = {
          uRadius: { value: radius },
          uPhase: { value: ((spec.offset || 0) * Math.PI) / 180 },
          uPeriod: { value: spec.period || 600 },
          uBodies: { value: Math.max(1, spec.bodies || 1) },
          uClock: { value: 0 },
          uLit: { value: 0 },
          uFade: { value: 0 },
          uInk: ink,
        };
        const mesh = new THREE.Mesh(
          new THREE.RingGeometry(Math.max(radius - 0.12, 0.05), radius + 0.12, 512, 1),
          veil(RING_VERTEX, RING_FRAGMENT, uniforms, false, THREE.DoubleSide),
        );
        mesh.rotation.x = -Math.PI / 2;
        mesh.renderOrder = 1;
        /* Rings 0..MAX_PLANETS-1 are rendered directly inside the unified DISC_FRAGMENT shader */
        mesh.visible = (spec.index || 0) >= MAX_PLANETS;
        orreryGroup.add(mesh);
        return { index: spec.index || 0, radius, uniforms, mesh, lit: 0, goal: 0 };
      });
      rebuildAsteroids(ringList);
    }

    function rebuildCrew(agentsList, fieldStars) {
      if (halos) {
        orreryGroup.remove(halos);
        halos.geometry.dispose();
        halos.material.dispose();
        halos = null;
      }
      if (genesisPreviewBody) {
        bodiesGroup.remove(genesisPreviewBody.group);
      }
      disposeTree(bodiesGroup);
      bodiesById.clear();

      const sunAgent = agentsList.find((a) => a.rank === "sun") || agentsList[0];
      if (sunAgent) {
        const sunSat = 0.35 + (sunAgent.warmth ?? 0.5) * 0.5;
        skyUniforms.uSunColour.value = colourOf(sunAgent.hue ?? 42, sunSat, 0.68);
        coronaUniforms.uColour.value = colourOf(sunAgent.hue ?? 42, sunSat, 0.76);
      }

      const initClock = typeof orbitSeconds === "number" ? orbitSeconds : 0;
      for (const agent of agentsList) {
        const body = buildCelestialBody(agent);
        const initWorld = orbitalWorldOf(agent, initClock);
        body.orbitalPos.set(initWorld.x, initWorld.y, initWorld.z);
        body.group.position.set(initWorld.x, initWorld.y, initWorld.z);
        bodiesById.set(agent.id, body);
        bodiesGroup.add(body.group);
      }
      if (genesisPreviewBody) {
        bodiesGroup.add(genesisPreviewBody.group);
      }

      haloStars = fieldStars.filter((star) => star.hasAttribute("data-orbit"));
      const orbiterAgents = agentsList.filter((a) => a.orbit);
      const haloCount = haloStars.length || orbiterAgents.length;
      if (haloCount > 0) {
        const haloGeometry = new THREE.BufferGeometry();
        const positions = new Float32Array(haloCount * 3);
        const colours = new Float32Array(haloCount * 3);
        const haloSizes = new Float32Array(haloCount);
        const phases = new Float32Array(haloCount);
        if (haloStars.length > 0) {
          haloStars.forEach((star, i) => {
            const colour = colourOf(hueOf(star), 0.32, ACCENT_LIGHTNESS);
            colours.set([colour.r, colour.g, colour.b], i * 3);
            haloSizes[i] = readOrbit(star, "--body-d") || 0.72;
            phases[i] = readOrbit(star, "--drift") || 0;
          });
        } else {
          orbiterAgents.forEach((agent, i) => {
            const colour = colourOf(agent.hue ?? 42, 0.32, ACCENT_LIGHTNESS);
            colours.set([colour.r, colour.g, colour.b], i * 3);
            haloSizes[i] = agent.diameter || 0.72;
            phases[i] = agent.drift || 0;
          });
        }
        haloGeometry.setAttribute("position", new THREE.BufferAttribute(positions, 3));
        haloGeometry.setAttribute("aColour", new THREE.BufferAttribute(colours, 3));
        haloGeometry.setAttribute("aSize", new THREE.BufferAttribute(haloSizes, 1));
        haloGeometry.setAttribute("aPhase", new THREE.BufferAttribute(phases, 1));
        haloGeometry.setAttribute("aLit", new THREE.BufferAttribute(new Float32Array(haloCount), 1));
        halos = new THREE.Points(haloGeometry, veil(HALO_VERTEX, HALO_FRAGMENT, haloUniforms));
        halos.frustumCulled = false;
        halos.renderOrder = 3;
        orreryGroup.add(halos);
      }

      /* The central Singularity renders its own gravitationally lensed accretion disk;
       * keep the legacy 2D spiky corona plane hidden so it never creates a white ball. */
      corona.visible = false;
    }

    let lastRawScene = null;
    let cachedParsedScene = null;

    function parseSceneManifest() {
      const raw = field.getAttribute("data-orrery-scene");
      if (raw) {
        if (raw === lastRawScene && cachedParsedScene) return cachedParsedScene;
        try {
          const parsed = JSON.parse(raw);
          if (parsed && Array.isArray(parsed.agents)) {
            lastRawScene = raw;
            cachedParsedScene = parsed;
            return parsed;
          }
        } catch (_) {
          // Malformed manifest yields an empty scene.
        }
      }
      return { rings: [], agents: [], circles: [], whispers: [] };
    }

    let lastSyncRawScene = null;
    let lastSyncExtent = "";

    /** Re-read the server's rings and crew across all views. */
    function syncScene() {
      const rawScene = field.getAttribute("data-orrery-scene");
      const rawExtent = field.getAttribute("data-orrery-extent") || "";
      const needFieldHalos =
        cosmosData("data-view") === "field" &&
        haloStars.length === 0 &&
        Boolean($("[data-constellation] .star[data-orbit]", field));
      if (
        rawScene &&
        rawScene === lastSyncRawScene &&
        rawExtent === lastSyncExtent &&
        ringKey !== "" &&
        crewKey !== "" &&
        !needFieldHalos &&
        haloStars.every((s) => s.isConnected)
      ) {
        return;
      }
      sceneManifest = parseSceneManifest();
      const ringList = sceneManifest.rings || [];
      const nextRings = ringList
        .map((r) => `${r.index}:${r.radius}:${r.period}:${r.bodies}:${r.offset}`)
        .join(" ");
      const fieldStars = $$("[data-constellation] .star");
      const extent = parseFloat(rawExtent) || view.extent;
      const agentsList = sceneManifest.agents || [];
      const nextCrew = `${extent}|${agentsList.map((a) => `${a.id}:${a.seed || a.id}:${a.hue}:${a.rigor}:${a.warmth}:${a.energy}`).join(" ")}`;
      if (nextRings !== ringKey) {
        ringKey = nextRings;
        rebuildRings(ringList);
        crewKey = "";
      }
      if (nextCrew !== crewKey) {
        crewKey = nextCrew;
        view.extent = extent;
        rebuildCrew(agentsList, fieldStars);
      } else if (cosmosData("data-view") === "field") {
        haloStars = fieldStars.filter((star) => star.hasAttribute("data-orbit"));
      }
      lastSyncRawScene = rawScene;
      lastSyncExtent = rawExtent;
    }

    /* camera rig: automatic 3D choreography across field, intimate, and circle views */
    const restElevation =
      ((parseFloat(field.getAttribute("data-orrery-elevation") || "") || 38) * Math.PI) / 180;
    const CAM_OMEGA = 7.6;
    const FADE_OMEGA = 8.0;
    const FIELD_SHIFT_Y_RATIO = 0.035;
    let pendingFlight = null;
    const rig = {
      azimuth: 0,
      azimuthVel: 0,
      azimuthGoal: 0,
      elevation: restElevation,
      elevationVel: 0,
      elevationGoal: restElevation,
      lean: 1,
      leanVel: 0,
      leanGoal: 1,
      shiftYRatio: FIELD_SHIFT_Y_RATIO,
      shiftYVel: 0,
      shiftYRatioGoal: FIELD_SHIFT_Y_RATIO,
      target: new THREE.Vector3(),
      targetVel: new THREE.Vector3(),
      aim: new THREE.Vector3(),
      baseDistance: 20,
      distanceVel: 0,
      baseDistanceGoal: 20,
      distance: 20,
      distanceGoal: 20,
    };
    const view = {
      extent: 4.7,
      mix: 1,
      fieldMix: 1,
      fieldMixVel: 0,
      fieldMixGoal: 1,
      intro: 0.28,
      stamp: 0,
      ready: false,
      lastMode: "field",
      lastViewId: "",
    };
    const frame = {
      field: null,
      stars: null,
      loginCard: null,
      width: 0,
      height: 0,
      dpr: 0,
      nextShiftX: 0,
      shiftX: NaN,
      shiftY: NaN,
      offsetChanged: false,
      dirty: true,
      lastMode: "",
      lastGenesis: false,
    };
    let dprScale = 1.0;
    let dprEmaMs = 16.0;
    let dprSlowStreak = 0;
    let dprFastStreak = 0;
    let dprCooldown = 0;
    let dprWasActive = false;
    const scratch = new THREE.Vector3();
    const sample = new THREE.Vector3();
    const camForward = new THREE.Vector3(0, 0, -1);
    const camRight = new THREE.Vector3(1, 0, 0);
    const camUp = new THREE.Vector3(0, 1, 0);
    const studioLightScratch = new THREE.Vector3();
    const studioColScratch = new THREE.Color();
    const raycaster = typeof THREE.Raycaster === "function" ? new THREE.Raycaster() : null;
    const pointerNdc = new THREE.Vector2();
    let fitCacheKey = "";
    let fitCacheVal = 20;

    function measureLoginCard(el) {
      if (!el || typeof el.getBoundingClientRect !== "function") return null;
      const rect = el.getBoundingClientRect();
      const layoutHeight =
        typeof el.offsetHeight === "number" && el.offsetHeight > 0 ? el.offsetHeight : rect.height;
      if (!(layoutHeight > 0)) return null;
      const parent = el.offsetParent;
      if (
        parent &&
        typeof parent.getBoundingClientRect === "function" &&
        typeof el.offsetTop === "number"
      ) {
        const parentRect = parent.getBoundingClientRect();
        return {
          top: parentRect.top + (parent.clientTop || 0) + el.offsetTop,
          height: layoutHeight,
        };
      }
      const centerY = rect.top + rect.height * 0.5;
      return {
        top: centerY - layoutHeight * 0.5,
        height: layoutHeight,
      };
    }

    function measure() {
      const mode = cosmosData("data-view") || "field";
      const hasGenesis = Boolean(genesisState);
      const hasResizeObserver = typeof ResizeObserver === "function";
      if (
        !hasResizeObserver ||
        frame.dirty ||
        !frame.field ||
        mode !== frame.lastMode ||
        hasGenesis !== frame.lastGenesis
      ) {
        frame.field = field.getBoundingClientRect();
        frame.stars = ($("[data-constellation]", field) || field).getBoundingClientRect();
        frame.loginCard = measureLoginCard($(".login__card"));
        frame.dirty = false;
        frame.lastMode = mode;
        frame.lastGenesis = hasGenesis;
      }
      const fieldBox = frame.field;
      const starBox = frame.stars;
      const width = Math.max(1, Math.round(fieldBox.width));
      const height = Math.max(1, Math.round(fieldBox.height));
      const MAX_RENDER_PIXELS = 4147200;
      const rawBaseDpr = Math.min(window.devicePixelRatio || 1, 1.5);
      const pixelBudgetDpr = Math.sqrt(MAX_RENDER_PIXELS / Math.max(1, width * height));
      const baseDpr = Math.min(rawBaseDpr, Math.max(0.75, pixelBudgetDpr));
      const minDpr = Math.min(baseDpr, 0.75);
      const dpr = Math.max(minDpr, Math.round(baseDpr * dprScale * 1000) / 1000);
      if (width !== frame.width || height !== frame.height || dpr !== frame.dpr) {
        frame.width = width;
        frame.height = height;
        frame.dpr = dpr;
        renderer.setPixelRatio(dpr);
        renderer.setSize(width, height, false);
        if (skyCacheTarget) {
          skyCacheTarget.setSize(
            Math.max(1, Math.round(width * dpr)),
            Math.max(1, Math.round(height * dpr)),
          );
          lastSkyCacheKey = "";
        }
        camera.aspect = width / height;
        frame.offsetChanged = true;
      }
      frame.nextShiftX =
        fieldBox.left + fieldBox.width / 2 - (starBox.left + starBox.width / 2);
    }

    function applyViewOffset(shiftY) {
      const width = frame.width;
      const height = frame.height;
      const shiftX = frame.nextShiftX || 0;
      if (
        frame.offsetChanged ||
        shiftX !== frame.shiftX ||
        !(Math.abs(shiftY - frame.shiftY) < 1e-4)
      ) {
        frame.offsetChanged = false;
        frame.shiftX = shiftX;
        frame.shiftY = shiftY;
        camera.setViewOffset(width, height, shiftX, shiftY, width, height);
        skyUniforms.uAspect.value = camera.aspect;
        skyUniforms.uViewShift.value.set((2.0 * shiftX) / width, (-2.0 * shiftY) / height);
        lastSkyCacheKey = "";
      }
    }

    function placeCamera(distance, azimuth, elevation, target) {
      const flat = Math.cos(elevation) * distance;
      camera.position.set(
        target.x + flat * Math.sin(azimuth),
        target.y + Math.sin(elevation) * distance,
        target.z + flat * Math.cos(azimuth),
      );
      camera.lookAt(target);
      camera.updateMatrixWorld();
    }

    /** Pixel position of a world point on the page, with the camera as it stands. */
    function onPage(point) {
      scratch.copy(point).project(camera);
      return {
        x: frame.field.left + ((scratch.x + 1) / 2) * frame.width,
        y: frame.field.top + ((1 - scratch.y) / 2) * frame.height,
      };
    }

    /** Smallest distance that keeps the outer ring, and the labels under it, on the stars' layer. */
    function fitDistance(elevation) {
      const shiftX = frame.nextShiftX || 0;
      const fieldShiftY = frame.height * FIELD_SHIFT_Y_RATIO;
      const key = `${elevation.toFixed(4)}|${view.extent}|${frame.width}|${frame.height}|${frame.stars.left}|${frame.stars.width}|${shiftX}`;
      if (key === fitCacheKey) return fitCacheVal;
      const savedShiftY = Number.isFinite(frame.shiftY) ? frame.shiftY : fieldShiftY;
      camera.setViewOffset(
        frame.width,
        frame.height,
        shiftX,
        fieldShiftY,
        frame.width,
        frame.height,
      );
      const origin = new THREE.Vector3();
      const edgeX = 48;
      const topEdge = 32;
      const bottomMargin = 88;
      const fitExtent = Math.max(2.6, view.extent);
      const fits = (distance) => {
        placeCamera(distance, 0, elevation, origin);
        for (let i = 0; i < 32; i += 1) {
          const angle = (Math.PI * 2 * i) / 32;
          sample.set(fitExtent * Math.cos(angle), 0, fitExtent * Math.sin(angle));
          const at = onPage(sample);
          if (
            at.x < frame.stars.left + edgeX ||
            at.x > frame.stars.right - edgeX ||
            at.y < frame.stars.top + topEdge ||
            at.y > frame.stars.bottom - bottomMargin
          ) {
            return false;
          }
        }
        return true;
      };
      let low = 1;
      let high = 400;
      for (let step = 0; step < 22; step += 1) {
        const middle = (low + high) / 2;
        if (fits(middle)) high = middle;
        else low = middle;
      }
      camera.setViewOffset(
        frame.width,
        frame.height,
        shiftX,
        savedShiftY,
        frame.width,
        frame.height,
      );
      fitCacheKey = key;
      fitCacheVal = high;
      return high;
    }

    function interactive(target) {
      return (
        target instanceof Element &&
        Boolean(target.closest("a, button, input, textarea, select, summary, dialog, .star, .stream, .souffle, .circles"))
      );
    }

    function pickBodyAt(clientX, clientY) {
      if (!raycaster || !frame.field || frame.width === 0 || frame.height === 0) return null;
      pointerNdc.x = ((clientX - frame.field.left) / frame.width) * 2 - 1;
      pointerNdc.y = -((clientY - frame.field.top) / frame.height) * 2 + 1;
      raycaster.setFromCamera(pointerNdc, camera);
      const meshes = [];
      bodiesById.forEach((b) => {
        if (b.group.visible) meshes.push(b.sphereMesh);
      });
      const hits = raycaster.intersectObjects(meshes, false);
      if (hits.length === 0) return null;
      const agentId = hits[0].object?.userData?.agentId;
      return agentId ? bodiesById.get(agentId) || null : null;
    }

    let pickRaf = 0;
    let pendingPickX = 0;
    let pendingPickY = 0;
    let pendingPickInteractive = false;

    function runPointerPick() {
      pickRaf = 0;
      if (!frame.field) return;
      const onField = (cosmosData("data-view") || "field") === "field" && !genesisState;
      const picked =
        onField && !pendingPickInteractive ? pickBodyAt(pendingPickX, pendingPickY) : null;
      const nextHover = picked ? picked.id : null;
      if (nextHover !== hoveredAgentId) {
        hoveredAgentId = nextHover;
        followOrbit();
      }
    }

    field.addEventListener("dragstart", (event) => {
      event.preventDefault();
    });
    field.addEventListener("pointermove", (event) => {
      if (!frame.field || document.hidden || (typeof shouldPauseOrbit === "function" && shouldPauseOrbit())) return;
      pendingPickX = event.clientX;
      pendingPickY = event.clientY;
      pendingPickInteractive = interactive(event.target);
      if (typeof requestAnimationFrame === "function") {
        if (!pickRaf) pickRaf = requestAnimationFrame(runPointerPick);
      } else {
        runPointerPick();
      }
    });
    field.addEventListener("click", (event) => {
      if (interactive(event.target) || typeof event.clientX !== "number") return;
      const picked = pickBodyAt(event.clientX, event.clientY);
      if (picked && typeof window.location !== "undefined") {
        const openCircleForm = $("[data-group-create-form], [data-circle-rename-form]:not([hidden])");
        const ritualDetails = document.getElementById ? document.getElementById("circle-form") : null;
        const selectingCircle =
          (ritualDetails && ritualDetails.open) ||
          Boolean($("[data-circle-rename-form]:not([hidden])"));
        if (selectingCircle && openCircleForm) {
          const box = $(`input[name="members"][value="${cssEscape(picked.id)}"]`, openCircleForm);
          if (box) {
            box.checked = !box.checked;
            if (typeof riseMoon === "function") riseMoon(box);
            followOrbit();
          }
        } else if (typeof navigate === "function") {
          hoveredAgentId = null;
          for (const ring of rings) {
            ring.goal = 0;
          }
          pendingFlight = { mode: "intimate", viewId: picked.id };
          navigate(picked.group.userData.href, "push");
        }
      }
    });
    field.addEventListener("pointerleave", () => {
      if (pickRaf && typeof cancelAnimationFrame === "function") {
        cancelAnimationFrame(pickRaf);
        pickRaf = 0;
      }
      if (hoveredAgentId !== null) {
        hoveredAgentId = null;
        followOrbit();
      }
    });
    if (typeof ResizeObserver === "function") {
      const ro = new ResizeObserver(() => {
        frame.dirty = true;
        followOrbit();
      });
      ro.observe(field);
      const loginMain = $(".login");
      if (loginMain) ro.observe(loginMain);
      const loginCardTarget = $(".login__card");
      if (loginCardTarget) {
        ro.observe(loginCardTarget);
        if (typeof loginCardTarget.addEventListener === "function") {
          loginCardTarget.addEventListener(
            "animationend",
            () => {
              frame.dirty = true;
              followOrbit();
            },
            { once: true },
          );
        }
      }
    }
    if (document.fonts && document.fonts.ready && typeof document.fonts.ready.then === "function") {
      document.fonts.ready.then(() => {
        frame.dirty = true;
        followOrbit();
      });
    }
    canvas.addEventListener("webglcontextlost", (event) => {
      event.preventDefault();
      canvas.remove();
      orrery = null;
      if (!document.hidden) wakeOrrery();
      followOrbit();
    });

    function settled(value, goal) {
      return Math.abs(value - goal) < 0.0008;
    }

    /**
     * Exact analytical step for a 2nd-order critically damped harmonic oscillator
     * (`x'' + 2 * omega * x' + omega^2 * (x - goal) = 0`): accelerates smoothly from rest
     * (`v(0) = 0`), glides without overshoot, and preserves C1 velocity continuity if redirected.
     */
    function stepSpring(value, vel, goal, omega, dt, instant) {
      if (instant) {
        return { value: goal, vel: 0 };
      }
      if (!(dt > 0)) {
        return { value, vel };
      }
      const d = value - goal;
      if (Math.abs(d) < 0.0008 && Math.abs(vel) < 0.005) {
        return { value: goal, vel: 0 };
      }
      const e = Math.exp(-omega * dt);
      const c = vel + omega * d;
      return {
        value: goal + (d + c * dt) * e,
        vel: (vel - c * omega * dt) * e,
      };
    }

    function stepSpringVec3(pos, vel, goal, omega, dt, instant) {
      if (instant) {
        pos.copy(goal);
        vel.set(0, 0, 0);
        return;
      }
      if (!(dt > 0)) return;
      const e = Math.exp(-omega * dt);
      const stepAxis = (v, vv, g) => {
        const d = v - g;
        if (Math.abs(d) < 0.0008 && Math.abs(vv) < 0.005) return [g, 0];
        const c = vv + omega * d;
        return [g + (d + c * dt) * e, (vv - c * omega * dt) * e];
      };
      const [nx, vx] = stepAxis(pos.x, vel.x, goal.x);
      const [ny, vy] = stepAxis(pos.y, vel.y, goal.y);
      const [nz, vz] = stepAxis(pos.z, vel.z, goal.z);
      pos.set(nx, ny, nz);
      vel.set(vx, vy, vz);
    }

    function orbitalWorldOf(agent, clock) {
      if (!agent.orbit) return { x: 0, y: 0, z: 0 };
      const p = ringWorld(agent.orbit.radius, agent.orbit.phase, agent.orbit.period, clock);
      return { x: p.x, y: 0, z: p.z };
    }

    function advanceBodyMoons(body, dt, shaderTime, bodyFade) {
      const moonSpeedMult = Math.max(
        0.08,
        (1.0 + 0.18 * body.activeMix) *
          (1.0 - 0.55 * body.dreamMix) *
          (1.0 - 0.90 * body.holdMix),
      );
      const bSunDir = body.bodyUniforms.uSunDir.value;
      const cPitch = Math.cos(body.eqPitch);
      const sPitch = Math.sin(body.eqPitch);
      const cTilt = Math.cos(body.tiltRad);
      const sTilt = Math.sin(body.tiltRad);
      body.moonMeshes.forEach((m) => {
        m.meanAnomaly = (m.meanAnomaly + dt * m.keplerSpeed * moonSpeedMult) % (Math.PI * 2);
        const M = m.meanAnomaly;
        const e = m.eccentricity;
        /* First-order Kepler equation: true anomaly nu & planetocentric radius r */
        const nu = M + 2 * e * Math.sin(M);
        const r = (m.semiMajor * (1 - e * e)) / (1 + e * Math.cos(nu));

        /* Prograde orbit in the planet's equatorial plane (+ small Laplace inclination) */
        const xEq = r * Math.cos(nu);
        const yEq = r * Math.sin(nu + m.ascNode) * Math.sin(m.inclination);
        const zEq = -r * Math.sin(nu) * Math.cos(m.inclination);

        /* Rotate by rotX(eqPitch) then rotZ(tiltRad) so moons share the exact ring/equatorial plane */
        const x1 = xEq;
        const y1 = yEq * cPitch - zEq * sPitch;
        const z1 = yEq * sPitch + zEq * cPitch;

        const mx = x1 * cTilt - y1 * sTilt;
        const my = x1 * sTilt + y1 * cTilt;
        const mz = z1;

        m.mesh.position.set(mx, my, mz);
        m.uniforms.uTime.value = shaderTime;
        m.uniforms.uSpinPhase.value = body.spinPhase;
        m.uniforms.uTilt.value = nu + m.ascNode;
        m.uniforms.uFade.value = bodyFade;
        m.uniforms.uSunDir.value.copy(bSunDir);
        m.uniforms.uSunColour.value.copy(skyUniforms.uSunColour.value);
        const alongSun = mx * bSunDir.x + my * bSunDir.y + mz * bSunDir.z;
        let eclipse = 1.0;
        if (alongSun < 0) {
          const perpSq = Math.max(0, mx * mx + my * my + mz * mz - alongSun * alongSun);
          const perpDist = Math.sqrt(perpSq);
          const penumbra = Math.max(
            0,
            Math.min(1, (perpDist - body.worldRadius * 0.78) / (body.worldRadius * 0.38)),
          );
          eclipse = 0.08 + 0.92 * penumbra;
        }
        m.uniforms.uEclipse.value =
          eclipse * Math.max(0.12, 1.0 - 0.22 * body.dreamMix - 0.54 * body.holdMix - 0.26 * body.peerDim);
      });
    }

    function orientBodyToCamera(body, studioMix) {
      const camDist = camera.position.distanceTo(body.group.position);
      const depthOrder = Math.max(10, Math.min(900, Math.round(500 - camDist * 12)));
      body.impostorMesh.renderOrder = depthOrder;
      body.impostorMesh.quaternion.copy(camera.quaternion);
      const viewDir = body.bodyUniforms.uViewDir.value
        .subVectors(body.group.position, camera.position)
        .normalize();
      body.bodyUniforms.uCamRight.value.copy(camRight);
      body.bodyUniforms.uCamUp.value.copy(camUp);
      if (studioMix > 0.001) {
        /* 3/4 front-top-left studio key light in camera space (~80% lit disc + subtle crescent rim),
         * blended smoothly with heliocentric sunlight across the camera flight */
        studioLightScratch
          .set(
            -0.84 * viewDir.x - 0.42 * camRight.x + 0.34 * camUp.x,
            -0.84 * viewDir.y - 0.42 * camRight.y + 0.34 * camUp.y,
            -0.84 * viewDir.z - 0.42 * camRight.z + 0.34 * camUp.z,
          )
          .normalize();
        body.bodyUniforms.uSunDir.value.lerp(studioLightScratch, studioMix).normalize();
        if (body.shape.bodyType === 0) {
          const fieldEc = 1.0 - 0.22 * body.dreamMix;
          const studioEc = 0.42 * (1.0 - 0.22 * body.dreamMix - 0.24 * body.peerDim);
          body.bodyUniforms.uEclipse.value = lerp(fieldEc, studioEc, studioMix);
        } else {
          studioColScratch.copy(ink.value).lerp(skyUniforms.uSunColour.value, 0.22);
          body.bodyUniforms.uSunColour.value.lerp(studioColScratch, studioMix);
          body.bodyUniforms.uEclipse.value *= 1.0 - 0.26 * body.peerDim * studioMix;
        }
      }
      body.moonMeshes.forEach((m) => {
        if (studioMix > 0.001) {
          m.uniforms.uSunDir.value.copy(body.bodyUniforms.uSunDir.value);
          m.uniforms.uSunColour.value.copy(body.bodyUniforms.uSunColour.value);
        }
        const mp = m.mesh.position;
        const moonAlongView = mp.x * viewDir.x + mp.y * viewDir.y + mp.z * viewDir.z;
        const relOrder =
          moonAlongView < 0
            ? 1 + (moonAlongView < -body.worldRadius * 1.9 ? 1 : 0)
            : -1 - (moonAlongView > body.worldRadius * 1.9 ? 1 : 0);
        m.mesh.renderOrder = depthOrder + relOrder;
        if (moonAlongView > 0) {
          const perpSq = Math.max(
            0,
            mp.x * mp.x + mp.y * mp.y + mp.z * mp.z - moonAlongView * moonAlongView,
          );
          const perpDist = Math.sqrt(perpSq);
          const limbVis = Math.max(
            0,
            Math.min(1, (perpDist - body.worldRadius * 0.72) / (body.worldRadius * 0.22)),
          );
          m.uniforms.uFade.value *= limbVis;
        }
        m.mesh.quaternion.copy(camera.quaternion);
        m.uniforms.uViewDir.value.copy(viewDir);
        m.uniforms.uCamRight.value.copy(camRight);
        m.uniforms.uCamUp.value.copy(camUp);
      });
    }

    function activePreviewViewportEl() {
      if (genesisState) {
        if (genesisState.mode === "edit") {
          const dlg = $("[data-agent-edit-dialog][open]");
          if (dlg) return $("[data-genesis-viewport]", dlg);
        }
        const createDlg = $("[data-genesis-dialog][open]");
        if (createDlg) {
          const isModal =
            typeof createDlg.matches === "function" && createDlg.matches(":modal");
          if (cosmosData("data-crew-empty") === "true" || isModal) {
            return $("[data-genesis-viewport]", createDlg);
          }
        }
      }
      if (Array.isArray(councilPreviewMembers) && councilPreviewMembers.length > 0) {
        const renameForm = $("[data-circle-rename-form]:not([hidden])");
        if (renameForm) return $("[data-circle-viewport]", renameForm);
        const ritualEl =
          typeof document.getElementById === "function"
            ? document.getElementById("circle-form")
            : null;
        if (ritualEl && ritualEl.open) {
          return $("[data-circle-viewport]", ritualEl);
        }
      }
      return null;
    }

    function measurePreviewViewport() {
      if (!frame.field || frame.width <= 0 || frame.height <= 0) return null;
      const el = activePreviewViewportEl();
      if (!el || typeof el.getBoundingClientRect !== "function") return null;
      const rect = el.getBoundingClientRect();
      if (!rect || !(rect.width > 4) || !(rect.height > 4)) return null;
      const clipEl = typeof el.closest === "function" ? el.closest(".genesis__columns") : null;
      const clipRect =
        clipEl && typeof clipEl.getBoundingClientRect === "function"
          ? clipEl.getBoundingClientRect()
          : null;
      const minLeft = clipRect && clipRect.width > 0 ? Math.max(frame.field.left, clipRect.left) : frame.field.left;
      const minTop = clipRect && clipRect.height > 0 ? Math.max(frame.field.top, clipRect.top) : frame.field.top;
      const maxRight =
        clipRect && clipRect.width > 0 ? Math.min(frame.field.right, clipRect.right) : frame.field.right;
      const maxBottom =
        clipRect && clipRect.height > 0
          ? Math.min(frame.field.bottom, clipRect.bottom)
          : frame.field.bottom;
      const clipLeft = Math.max(rect.left, minLeft);
      const clipTop = Math.max(rect.top, minTop);
      const clipRight = Math.min(rect.right, maxRight);
      const clipBottom = Math.min(rect.bottom, maxBottom);
      const vw = rect.width;
      const vh = rect.height;
      const vx = rect.left - frame.field.left;
      const vyBottom = frame.height - (rect.top - frame.field.top + vh);
      const sw = Math.max(0, clipRight - clipLeft);
      const sh = Math.max(0, clipBottom - clipTop);
      const sx = clipLeft - frame.field.left;
      const syBottom = frame.height - (clipTop - frame.field.top + sh);
      return { vx, vyBottom, vw, vh, sx, syBottom, sw, sh };
    }

    function computeIsActive() {
      if (
        frame.dirty ||
        genesisState !== null ||
        councilPreviewMembers !== null ||
        pendingFlight !== null ||
        petrovaMix > 0.002 ||
        sunPetrovaMix > 0.002 ||
        petrovaArcs.some((a) => a.pairKey !== "") ||
        rings.some((r) => !settled(r.lit, r.goal)) ||
        hoveredCircleId !== null ||
        hoveredAgentId !== null ||
        view.intro < 0.999 ||
        !settled(view.fieldMix, view.fieldMixGoal) ||
        !settled(rig.distance, rig.distanceGoal) ||
        !settled(rig.azimuth, rig.azimuthGoal) ||
        !settled(rig.elevation, rig.elevationGoal) ||
        !settled(rig.lean, rig.leanGoal) ||
        !settled(rig.shiftYRatio, rig.shiftYRatioGoal) ||
        rig.target.distanceTo(rig.aim) > 0.001 ||
        (Array.isArray(circlePreviewMembers) && circlePreviewMembers.length >= 2) ||
        (Array.isArray(councilPreviewMembers) && councilPreviewMembers.length > 0)
      ) {
        return true;
      }
      let active = false;
      bodiesById.forEach((b) => {
        if (
          !settled(b.conjoinMix, b.conjoinGoal) ||
          !settled(b.presenceMix, b.presenceGoal) ||
          !settled(b.currentScale, b.scaleGoal) ||
          !settled(b.councilAdvance, b.councilAdvanceGoal)
        ) {
          active = true;
          return;
        }
        if (!b.group.visible) return;
        const sc = b.stateCode;
        const rawAct = sc === 2 || sc === 3 || sc === 4;
        const actGoal = rawAct || (sc === 1 && b.activeHold > 0) ? 1 : 0;
        const toolSusGoal = sc === 4 ? 1 : 0;
        const speakBaseGoal = sc === 3 ? 0.56 : 0;
        const holdGoal = sc === 7 ? 1 : 0;
        const queuedGoal = sc === 1 ? 1 : 0;
        const dreamGoal = sc === 5 ? 1 : 0;
        const errorGoal = sc === 6 ? 1 : 0;
        if (
          !settled(b.activeMix, actGoal) ||
          !settled(b.toolSustain, toolSusGoal) ||
          b.toolImpulse > 0.002 ||
          !settled(b.speakBase, speakBaseGoal) ||
          b.speakPulse > 0.002 ||
          b.speakPulseTarget > 0.002 ||
          !settled(b.holdMix, holdGoal) ||
          !settled(b.queuedMix, queuedGoal) ||
          !settled(b.dreamMix, dreamGoal) ||
          !settled(b.errorMix, errorGoal) ||
          !settled(b.peerDim, b.peerDimGoal)
        ) {
          active = true;
        }
      });
      return active;
    }

    /**
     * Advance the 3D celestial bodies, council conjunction, and camera choreography.
     */
    function paint(now, clock) {
      const rawDtMs = view.stamp > 0 ? now - view.stamp : 0;
      const seconds = rawDtMs / 1000;
      const dt = Math.min(0.1, Math.max(0, seconds));
      view.stamp = now;
      const activeBefore = computeIsActive();
      if (rawDtMs > 0 && rawDtMs < 120 && (activeBefore || dprScale < 0.999)) {
        if (activeBefore && dprWasActive) {
          dprEmaMs = dprEmaMs * 0.80 + rawDtMs * 0.20;
          if (dprCooldown > 0) {
            dprCooldown -= 1;
          } else if (dprEmaMs > 22.5) {
            dprSlowStreak += 1;
            dprFastStreak = 0;
            if (dprSlowStreak >= 10) {
              const rawBaseDpr = Math.min(window.devicePixelRatio || 1, 1.5);
              const minScale = Math.min(1.0, 1.0 / rawBaseDpr);
              const nextScale = Math.max(minScale, Math.round(dprScale * 0.85 * 1000) / 1000);
              if (nextScale < dprScale - 1e-4) {
                dprScale = nextScale;
                dprCooldown = 16;
                dprSlowStreak = 0;
              }
            }
          } else if (dprEmaMs < 17.5 && dprScale < 0.999) {
            dprFastStreak += 1;
            dprSlowStreak = 0;
            if (dprFastStreak >= 30) {
              dprScale = Math.min(1.0, Math.round((dprScale / 0.85) * 1000) / 1000);
              if (dprScale > 0.98) dprScale = 1.0;
              dprCooldown = 20;
              dprFastStreak = 0;
            }
          } else {
            dprSlowStreak = 0;
            dprFastStreak = 0;
          }
        } else if (!activeBefore && dprScale < 0.999 && rawDtMs < 20) {
          dprEmaMs = dprEmaMs * 0.85 + rawDtMs * 0.15;
          if (dprCooldown > 0) {
            dprCooldown -= 1;
          } else {
            dprFastStreak += 1;
            if (dprFastStreak >= 30) {
              dprScale = Math.min(1.0, Math.round((dprScale / 0.85) * 1000) / 1000);
              if (dprScale > 0.98) dprScale = 1.0;
              dprCooldown = 20;
              dprFastStreak = 0;
            }
          }
        }
      }
      dprWasActive = activeBefore;
      const instant = !view.ready;
      const onLogin = Boolean(field.classList && field.classList.contains("login__sky"));
      const domMode = cosmosData("data-view") || (onLogin ? "intimate" : "field");
      const domViewId = cosmosData("data-view-id") || (onLogin ? "helios" : "");
      if (pendingFlight && domMode === pendingFlight.mode && domViewId === pendingFlight.viewId) {
        pendingFlight = null;
      }
      const circleRitualEl =
        typeof document.getElementById === "function"
          ? document.getElementById("circle-form")
          : null;
      if (
        circleRitualEl &&
        !circleRitualEl.open &&
        !Boolean($("[data-circle-rename-form]:not([hidden])")) &&
        Array.isArray(councilPreviewMembers) &&
        councilPreviewMembers.length > 0
      ) {
        councilPreviewMembers = null;
        circlePreviewMembers = null;
      }
      const creatingInGenesis = Boolean(
        genesisState && genesisState.mode === "create" && genesisPreviewBody,
      );
      const previewingCouncil =
        !creatingInGenesis &&
        Array.isArray(councilPreviewMembers) &&
        councilPreviewMembers.length > 0;
      const mode = previewingCouncil
        ? "circle"
        : pendingFlight
          ? pendingFlight.mode
          : domMode;
      const viewId = pendingFlight ? pendingFlight.viewId : domViewId;
      const onField = mode === "field" && !creatingInGenesis;
      syncScene();
      measure();

      const ease = (rate) => 1 - Math.exp(-rate * dt);
      view.mix = lerp(view.mix, 1, ease(3.0));
      view.intro = Math.min(1, view.intro + dt / 2.6);
      const intro = 1 - Math.pow(1 - view.intro, 3);
      view.fieldMixGoal = onField ? 1 : 0;
      const fMix = stepSpring(
        view.fieldMix,
        view.fieldMixVel,
        view.fieldMixGoal,
        CAM_OMEGA,
        dt,
        instant,
      );
      view.fieldMix = fMix.value;
      view.fieldMixVel = fMix.vel;

      /* Determine active circle members when in `circle` view */
      let circleMembers = [];
      if (previewingCouncil) {
        circleMembers = councilPreviewMembers;
      } else if (mode === "circle") {
        const foundCircle = (sceneManifest.circles || []).find((c) => c.id === viewId);
        if (foundCircle && Array.isArray(foundCircle.members)) {
          circleMembers = foundCircle.members;
        } else {
          circleMembers = $$("[data-constellation] .star")
            .map((s) => s.getAttribute("data-agent-id"))
            .filter(Boolean);
        }
      }
      const circleSet = new Set(circleMembers);

      /* Update every 3D celestial body's orbital position, council conjunction flight, and shaders */
      const time = now / 1000;
      const shaderTime = time;
      const sunId =
        (sceneManifest.agents || []).find((a) => a.rank === "sun")?.id ||
        (sceneManifest.agents || [])[0]?.id ||
        "";
      const sunRef = bodiesById.get(sunId);

      bodiesById.forEach((body) => {
        if (!body.starEl || !body.starEl.isConnected) {
          body.starEl = starOf(body.id);
        }
        const starEl = body.starEl;
        if (starEl && typeof starState === "function") {
          const domState = starState(starEl);
          if (domState) body.stateCode = stateCodeOf(domState);
        }
      });

      const anyCouncilSpotlight =
        mode === "circle" &&
        !previewingCouncil &&
        circleMembers.some((id) => {
          const cb = bodiesById.get(id);
          if (!cb) return false;
          const csc = cb.stateCode;
          return csc === 2 || csc === 3 || csc === 4 || csc === 7;
        });

      bodiesById.forEach((body) => {
        const starEl = body.starEl;
        if (starEl && starEl.hasAttribute("data-orbit")) {
          const domWorld = starWorld(starEl, clock);
          if (domWorld) body.orbitalPos.set(domWorld.x, 0, domWorld.z);
        } else {
          const w = orbitalWorldOf(body.agent, clock);
          body.orbitalPos.set(w.x, w.y, w.z);
        }

        const snapNear = (v, g) => (Math.abs(v - g) < 0.0008 ? g : v);
        const sc = body.stateCode;
        if (sc === 4 && body.prevStateCode !== 4) {
          body.toolImpulse = 1.0;
        }
        body.prevStateCode = sc;

        /* 1. Anti-strobe active presence carrier (never dips on fast thinking <-> tool <-> speaking chains) */
        const rawAct = sc === 2 || sc === 3 || sc === 4;
        if (rawAct) {
          body.activeHold = 0.32;
        } else if (sc === 1 && body.activeHold > 0) {
          body.activeHold = Math.max(0, body.activeHold - dt);
        } else {
          body.activeHold = 0;
        }
        const actGoal = rawAct || (sc === 1 && body.activeHold > 0) ? 1 : 0;
        const actRate = actGoal > body.activeMix ? ease(6.8) : ease(5.2);
        body.activeMix = snapNear(lerp(body.activeMix, actGoal, actRate), actGoal);

        /* 2. Ballistic tool airglow swell (~750ms physical decay) + sustained cadence */
        if (sc !== 4 && body.toolImpulse > 0) {
          body.toolImpulse *= Math.exp(-dt * 4.4);
          if (body.toolImpulse < 0.002) body.toolImpulse = 0;
        }
        const toolSusGoal = sc === 4 ? 1 : 0;
        const toolSusRate = toolSusGoal > body.toolSustain ? ease(3.6) : ease(5.6);
        body.toolSustain = snapNear(lerp(body.toolSustain, toolSusGoal, toolSusRate), toolSusGoal);
        body.toolPulse = Math.max(body.toolImpulse, body.toolSustain * 0.68);

        /* 3. Vocal exospheric airglow / coronal breath driven by speaking + streaming message.delta beats */
        const speakBaseGoal = sc === 3 ? 0.56 : 0;
        const speakBaseRate = speakBaseGoal > body.speakBase ? ease(6.6) : ease(5.2);
        body.speakBase = snapNear(lerp(body.speakBase, speakBaseGoal, speakBaseRate), speakBaseGoal);
        if (body.speakPulseTarget > 0) {
          body.speakPulseTarget *= Math.exp(-dt * 5.4);
          if (body.speakPulseTarget < 0.002) body.speakPulseTarget = 0;
        }
        const pulseRate =
          body.speakPulseTarget > body.speakPulse ? ease(15.0) : ease(5.4);
        body.speakPulse = snapNear(
          lerp(body.speakPulse, body.speakPulseTarget, pulseRate),
          body.speakPulseTarget,
        );
        body.speakGlow = Math.min(1, body.speakBase + body.speakPulse * 0.44);

        /* 4. Eclipse stasis (awaiting_approval) & secondary astrophysical states */
        const holdGoal = sc === 7 ? 1 : 0;
        const queuedGoal = sc === 1 ? 1 : 0;
        const dreamGoal = sc === 5 ? 1 : 0;
        const errorGoal = sc === 6 ? 1 : 0;
        body.holdMix = snapNear(lerp(body.holdMix, holdGoal, ease(5.8)), holdGoal);
        body.queuedMix = snapNear(lerp(body.queuedMix, queuedGoal, ease(6.0)), queuedGoal);
        body.dreamMix = snapNear(lerp(body.dreamMix, dreamGoal, ease(5.5)), dreamGoal);
        body.errorMix = snapNear(lerp(body.errorMix, errorGoal, ease(6.0)), errorGoal);

        const memberIdx = mode === "circle" ? circleMembers.indexOf(body.id) : -1;
        const isSpotlight = sc === 2 || sc === 3 || sc === 4 || sc === 7;
        body.peerDimGoal =
          memberIdx >= 0 && anyCouncilSpotlight && !isSpotlight ? 0.55 : 0;
        body.peerDim = snapNear(
          lerp(body.peerDim, body.peerDimGoal, ease(5.8)),
          body.peerDimGoal,
        );

        body.bodyUniforms.uStateMix.value.set(
          body.activeMix,
          body.toolPulse,
          body.speakGlow,
          body.holdMix,
        );
        body.bodyUniforms.uAuxMix.value.set(
          body.queuedMix,
          body.dreamMix,
          body.errorMix,
          body.peerDim,
        );

        /* Continuous spin phase integration (accelerates gently when active; slows into relativistic stasis on hold) */
        const spinRateMult = Math.max(
          0.08,
          (1.0 + 0.30 * body.activeMix) *
            (1.0 - 0.62 * body.dreamMix) *
            (1.0 - 0.90 * body.holdMix),
        );
        body.spinPhase += dt * spinRateMult;

        body.councilAdvanceGoal =
          memberIdx >= 0 && !previewingCouncil && isSpotlight ? 0.062 : 0;
        const advStep = stepSpring(
          body.councilAdvance,
          body.councilAdvanceVel,
          body.councilAdvanceGoal,
          CAM_OMEGA,
          dt,
          instant,
        );
        body.councilAdvance = advStep.value;
        body.councilAdvanceVel = advStep.vel;

        if (memberIdx >= 0) {
          const count = Math.max(1, circleMembers.length);
          const u = count === 1 ? 0 : (memberIdx / (count - 1)) * 2 - 1;
          const halfSpan = Math.max(1.15, (count - 1) * 0.68);
          body.councilSeat.set(u * halfSpan, COUNCIL_HEIGHT, 0);
          body.conjoinGoal = 1;
        } else {
          body.conjoinGoal = 0;
        }

        const cj = stepSpring(
          body.conjoinMix,
          body.conjoinVel,
          body.conjoinGoal,
          CAM_OMEGA,
          dt,
          instant,
        );
        body.conjoinMix = cj.value;
        body.conjoinVel = cj.vel;

        const baseFieldScale = body.agent.rank === "sun" ? 1.44 : 1.32;
        const intimateScale = body.agent.rank === "sun" ? 0.80 : 1.0;
        const circleMemberScale =
          body.agent.rank === "sun"
            ? (0.72 / Math.max(0.72, body.diameter)) * 0.76
            : 0.72;
        body.scaleGoal = creatingInGenesis
          ? 1.0
          : mode === "circle" && memberIdx >= 0
            ? circleMemberScale
            : mode === "intimate"
              ? intimateScale
              : baseFieldScale;
        const scStep = stepSpring(
          body.currentScale,
          body.scaleVel,
          body.scaleGoal,
          CAM_OMEGA,
          dt,
          instant,
        );
        body.currentScale = scStep.value;
        body.scaleVel = scStep.vel;
        body.group.scale.setScalar(body.currentScale);

        if (body.conjoinMix === 0) {
          body.group.position.set(
            body.orbitalPos.x,
            body.orbitalPos.y,
            body.orbitalPos.z,
          );
        } else {
          const m = body.conjoinMix;
          const arcLift = Math.sin(m * Math.PI) * 0.35;
          body.group.position.set(
            lerp(body.orbitalPos.x, body.councilSeat.x, m),
            lerp(body.orbitalPos.y, body.councilSeat.y, m) + arcLift,
            lerp(body.orbitalPos.z, body.councilSeat.z, m),
          );
        }

        const spinSpeed = 0.044 + (body.agent.energy ?? 0.5) * 0.034;
        body.sphereMesh.rotation.y = body.spinPhase * spinSpeed;
        body.bodyUniforms.uTime.value = shaderTime;
        body.bodyUniforms.uSpinPhase.value = body.spinPhase;

        const hiddenInConv =
          creatingInGenesis ||
          (mode === "circle" && !circleSet.has(body.id)) ||
          (mode === "intimate" && body.id !== viewId);
        body.presenceGoal = hiddenInConv ? 0 : 1;
        const prStep = stepSpring(
          body.presenceMix,
          body.presenceVel,
          body.presenceGoal,
          FADE_OMEGA,
          dt,
          instant,
        );
        body.presenceMix = Math.max(0, Math.min(1, prStep.value));
        body.presenceVel = prStep.vel;
        const bodyFade = body.presenceMix * intro;
        body.group.visible = body.presenceMix > 0.002;
        body.bodyUniforms.uFade.value = bodyFade;

        /* Dynamic 3D stellar illumination vector from Helios to this celestial body */
        const sunPos = sunRef ? sunRef.group.position : null;
        let sx = (sunPos ? sunPos.x : 0) - body.group.position.x;
        let sy = (sunPos ? sunPos.y : 0) - body.group.position.y;
        let sz = (sunPos ? sunPos.z : 0) - body.group.position.z;
        const sLen = Math.hypot(sx, sy, sz);
        if (sLen > 1e-4) {
          sx /= sLen;
          sy /= sLen;
          sz /= sLen;
        } else {
          sx = -0.64;
          sy = 0.48;
          sz = 0.6;
        }
        body.bodyUniforms.uSunDir.value.set(sx, sy, sz).normalize();
        body.bodyUniforms.uSunColour.value.copy(skyUniforms.uSunColour.value);
        body.bodyUniforms.uEclipse.value = 1.0 - 0.22 * body.dreamMix;

        advanceBodyMoons(body, dt, shaderTime, bodyFade);
      });

      if (genesisPreviewBody) {
        genesisPreviewBody.group.visible = creatingInGenesis;
        if (creatingInGenesis) {
          genesisPreviewBody.spinPhase += dt;
          genesisPreviewBody.group.position.set(0, 0, 0);
          const spinSpeed = 0.044 + (genesisPreviewBody.agent.energy ?? 0.5) * 0.034;
          genesisPreviewBody.sphereMesh.rotation.y = genesisPreviewBody.spinPhase * spinSpeed;
          genesisPreviewBody.bodyUniforms.uTime.value = shaderTime;
          genesisPreviewBody.bodyUniforms.uSpinPhase.value = genesisPreviewBody.spinPhase;
          genesisPreviewBody.bodyUniforms.uFade.value = intro;
          genesisPreviewBody.bodyUniforms.uEclipse.value = 1.0;
          advanceBodyMoons(genesisPreviewBody, dt, shaderTime, intro);
        }
      }

      /* Camera choreography: Field vs Intimate (1:1 focus) vs Circle vs Genesis Observatory */
      if (creatingInGenesis) {
        rig.azimuthGoal = 0;
        rig.elevationGoal = 0.28;
        rig.aim.set(0, 0, 0);
        view.lastMode = "genesis-create";
      } else if (mode !== view.lastMode || (mode === "intimate" && viewId !== view.lastViewId)) {
        if (mode === "circle") {
          rig.azimuthGoal = 0;
          rig.elevationGoal = 0.28;
        } else if (mode === "intimate") {
          rig.elevationGoal = 0.28;
          const focused = bodiesById.get(viewId);
          if (focused && focused.agent.rank !== "sun") {
            const ox = focused.orbitalPos.x;
            const oz = focused.orbitalPos.z;
            const orbitR = Math.max(2.6, Math.hypot(ox, oz));
            rig.azimuthGoal = Math.max(-0.22, Math.min(0.22, (ox / orbitR) * 0.18));
          } else {
            rig.azimuthGoal = 0;
          }
        } else if (mode === "field") {
          rig.azimuthGoal = 0;
          rig.elevationGoal = restElevation;
          rig.leanGoal = 1;
          rig.aim.set(0, 0, 0);
        }
        view.lastMode = mode;
        view.lastViewId = viewId;
      }

      if (!creatingInGenesis) {
        if (mode === "intimate") {
          const focused = bodiesById.get(viewId);
          if (focused) {
            rig.aim.copy(focused.orbitalPos);
            if (focused.agent.rank !== "sun") {
              const ox = focused.orbitalPos.x;
              const oz = focused.orbitalPos.z;
              const orbitR = Math.max(2.6, Math.hypot(ox, oz));
              rig.azimuthGoal = Math.max(-0.22, Math.min(0.22, (ox / orbitR) * 0.18));
            }
          }
        } else if (mode === "circle") {
          rig.aim.set(0, COUNCIL_HEIGHT, 0);
        } else if (rig.leanGoal >= 0.99) {
          rig.aim.set(0, 0, 0);
        }
      }

      const LOGIN_PHI = 1.618033988749895;
      const LOGIN_SUN_RADIUS_PX = 52;
      let loginShiftYRatio = 0.18;
      if (onLogin && frame.field && frame.height > 0) {
        const cardRect = frame.loginCard;
        if (cardRect && cardRect.height > 0) {
          const desiredSunY = cardRect.top - LOGIN_SUN_RADIUS_PX * LOGIN_PHI;
          const centerScreenY = frame.field.top + frame.height * 0.5;
          loginShiftYRatio = (centerScreenY - desiredSunY) / frame.height;
        }
      }
      rig.shiftYRatioGoal = onLogin
        ? loginShiftYRatio
        : creatingInGenesis || previewingCouncil || mode === "intimate"
          ? 0.422
          : mode === "circle"
            ? 0.412
            : FIELD_SHIFT_Y_RATIO;

      const previewViewport = measurePreviewViewport();
      const hasPreviewViewport = Boolean(previewViewport);
      const snapPreview = hasPreviewViewport !== wasPreviewViewport;
      wasPreviewViewport = hasPreviewViewport;
      const camInstant = instant || snapPreview;

      const halfFovTan = Math.tan((camera.fov * Math.PI) / 360);
      const previewBodyDistance = (body, scale, previewAspect) => {
        const rSphere = (body ? body.worldRadius : 0.3024) * scale;
        const isSun = Boolean(body && body.agent && body.agent.rank === "sun");
        const hasRing = Boolean(body && body.shape && body.shape.bodyType === 1);
        const moonCount = body && body.moonMeshes ? body.moonMeshes.length : 0;
        const rVert = isSun
          ? rSphere * 1.56
          : hasRing
            ? rSphere * (moonCount > 0 ? 1.38 : 1.3)
            : rSphere * (moonCount > 0 ? 1.24 : 1.16);
        const rHoriz = isSun
          ? rSphere * 1.56
          : moonCount > 0
            ? rSphere * (hasRing ? 2.04 : 1.9)
            : hasRing
              ? rSphere * 1.76
              : rSphere * 1.2;
        const vertFill = isSun ? 0.88 : 0.84;
        const vertDist = rVert / (vertFill * halfFovTan);
        const horizDist = rHoriz / (0.86 * halfFovTan * previewAspect);
        return Math.max(1.35, vertDist, horizDist);
      };

      const fit = fitDistance(restElevation);
      if (hasPreviewViewport) {
        const previewAspect = Math.max(0.5, previewViewport.vw / Math.max(1, previewViewport.vh));
        if (creatingInGenesis) {
          rig.baseDistanceGoal = previewBodyDistance(genesisPreviewBody, 1.0, previewAspect);
        } else if (previewingCouncil) {
          const count = Math.max(1, circleMembers.length);
          const halfSpan = count === 1 ? 0 : Math.max(1.15, (count - 1) * 0.68);
          const spanDist = (halfSpan + 0.52) / (0.88 * halfFovTan * previewAspect);
          const vertDist = 0.36 / (0.82 * halfFovTan);
          rig.baseDistanceGoal = Math.max(1.65, vertDist, spanDist);
        } else if (mode === "intimate") {
          const focused = bodiesById.get(viewId);
          const isSun = Boolean(focused && focused.agent && focused.agent.rank === "sun");
          const scale = isSun ? 0.8 : 1.0;
          rig.baseDistanceGoal = previewBodyDistance(focused, scale, previewAspect);
        } else {
          rig.baseDistanceGoal = fit * rig.lean;
        }
      } else if (creatingInGenesis) {
        const diam = genesisPreviewBody.diameter;
        const mult = genesisPreviewBody.agent.rank === "sun" ? 17.5 : 16.8;
        rig.baseDistanceGoal = Math.max(12.0, diam * mult);
      } else if (mode === "intimate") {
        const focused = bodiesById.get(viewId);
        const diam = focused ? focused.diameter : 0.72;
        const mult = focused && focused.agent.rank === "sun" ? 17.5 : 16.8;
        rig.baseDistanceGoal = Math.max(12.0, diam * mult);
      } else if (mode === "circle") {
        const councilSpan = Math.max(1.15, (Math.max(2, circleMembers.length) - 1) * 0.68);
        const starsAspect = Math.max(
          0.75,
          (frame.stars ? frame.stars.width : frame.width) / Math.max(1, frame.height),
        );
        const spanDist = councilSpan / (0.78 * halfFovTan * starsAspect);
        rig.baseDistanceGoal = Math.max(12.2, spanDist);
      } else {
        rig.baseDistanceGoal = fit * rig.lean;
      }

      const azStep = stepSpring(
        rig.azimuth,
        rig.azimuthVel,
        rig.azimuthGoal,
        CAM_OMEGA,
        dt,
        camInstant,
      );
      rig.azimuth = azStep.value;
      rig.azimuthVel = azStep.vel;

      const elStep = stepSpring(
        rig.elevation,
        rig.elevationVel,
        rig.elevationGoal,
        CAM_OMEGA,
        dt,
        camInstant,
      );
      rig.elevation = elStep.value;
      rig.elevationVel = elStep.vel;

      const lnStep = stepSpring(rig.lean, rig.leanVel, rig.leanGoal, CAM_OMEGA, dt, camInstant);
      rig.lean = lnStep.value;
      rig.leanVel = lnStep.vel;

      const syStep = stepSpring(
        rig.shiftYRatio,
        rig.shiftYVel,
        rig.shiftYRatioGoal,
        CAM_OMEGA,
        dt,
        camInstant,
      );
      rig.shiftYRatio = syStep.value;
      rig.shiftYVel = syStep.vel;

      stepSpringVec3(rig.target, rig.targetVel, rig.aim, CAM_OMEGA, dt, camInstant);

      const distStep = stepSpring(
        rig.baseDistance,
        rig.distanceVel,
        rig.baseDistanceGoal,
        CAM_OMEGA,
        dt,
        camInstant,
      );
      rig.baseDistance = distStep.value;
      rig.distanceVel = distStep.vel;

      const introZoom = 1 + 0.22 * (1 - intro) * view.fieldMix;
      rig.distanceGoal = rig.baseDistanceGoal * introZoom;
      rig.distance = rig.baseDistance * introZoom;

      if (hasPreviewViewport) {
        const previewAspect = previewViewport.vw / Math.max(1, previewViewport.vh);
        if (typeof camera.clearViewOffset === "function") camera.clearViewOffset();
        if (Math.abs(camera.aspect - previewAspect) > 1e-4) {
          camera.aspect = previewAspect;
          camera.updateProjectionMatrix();
        }
        frame.offsetChanged = true;
        skyUniforms.uAspect.value = previewAspect;
        skyUniforms.uViewShift.value.set(0, 0);
      } else {
        const fullAspect = frame.width / Math.max(1, frame.height);
        if (Math.abs(camera.aspect - fullAspect) > 1e-4) {
          camera.aspect = fullAspect;
          camera.updateProjectionMatrix();
          frame.offsetChanged = true;
        }
        applyViewOffset(frame.height * rig.shiftYRatio);
      }

      const azimuth = rig.azimuth;
      const elevation = Math.min(1.5, Math.max(0.12, rig.elevation));
      placeCamera(rig.distance, azimuth, elevation, rig.target);

      /* Align raymarched impostor billboards, sightline Z-advance in council, depth order, and camera basis */
      camForward.set(0, 0, -1).applyQuaternion(camera.quaternion).normalize();
      camRight.set(1, 0, 0).applyQuaternion(camera.quaternion).normalize();
      camUp.set(0, 1, 0).applyQuaternion(camera.quaternion).normalize();
      const studioMix = creatingInGenesis ? 1 : 1 - view.fieldMix;
      bodiesById.forEach((body) => {
        if (body.conjoinMix > 0 && body.councilAdvance > 1e-5) {
          body.group.position.lerp(camera.position, body.councilAdvance * body.conjoinMix);
        }
        orientBodyToCamera(body, studioMix);
      });
      if (creatingInGenesis) {
        orientBodyToCamera(genesisPreviewBody, 1);
      }

      const skyFieldFade = hasPreviewViewport ? 0.26 : 0.34 + 0.66 * view.fieldMix;
      const bgFade = skyFieldFade * intro;
      const sunBody = sunRef;
      if (sunBody) {
        corona.position.copy(sunBody.group.position);
        skyUniforms.uSunPos.value.copy(sunBody.group.position);
      } else {
        skyUniforms.uSunPos.value.set(0, 0, 0);
      }
      skyUniforms.uCamPos.value.copy(camera.position);
      skyUniforms.uCamForward.value.copy(camForward);
      skyUniforms.uCamRight.value.copy(camRight);
      skyUniforms.uCamUp.value.copy(camUp);
      skyUniforms.uTime.value = shaderTime;
      skyUniforms.uFade.value = skyFieldFade;
      skyUniforms.uIntro.value = intro;
      coronaUniforms.uFade.value = view.fieldMix * (0.35 + 0.65 * bgFade);
      coronaUniforms.uTime.value = shaderTime;
      corona.quaternion.copy(camera.quaternion);
      const orbitFade = view.fieldMix * bgFade;
      haloUniforms.uTime.value = shaderTime;
      haloUniforms.uFade.value = orbitFade;
      const focalHeight = hasPreviewViewport ? previewViewport.vh : frame.height;
      haloUniforms.uFocal.value =
        (focalHeight / (2 * Math.tan((camera.fov * Math.PI) / 360))) * renderer.getPixelRatio();

      if (!onField) {
        hoveredAgentId = null;
        for (const ring of rings) {
          ring.goal = 0;
        }
      }
      const ringEase = 1 - Math.exp(-5.5 * (dt > 0 ? dt : 0.016));
      for (const ring of rings) {
        ring.lit = !onField && orbitFade < 0.01 ? 0 : lerp(ring.lit, ring.goal, ringEase);
        if (settled(ring.lit, ring.goal)) ring.lit = ring.goal;
        ring.uniforms.uLit.value = ring.lit;
        ring.uniforms.uClock.value = clock;
        ring.uniforms.uFade.value = orbitFade;
      }

      /* Populate unified dust disc & GPU asteroid belt uniforms from active orbiting planets */
      let planetIdx = 0;
      bodiesById.forEach((body) => {
        if (!body.agent.orbit || planetIdx >= MAX_PLANETS) return;
        const ringIdx = body.agent.orbit.ring ?? planetIdx;
        const ringObj = rings.find((r) => r.index === ringIdx);
        const isHovered = onField && hoveredAgentId === body.id ? 1 : 0;
        const px = body.orbitalPos.x;
        const pz = body.orbitalPos.z;
        const pLen = Math.hypot(px, pz);
        const dirX = pLen > 1e-4 ? px / pLen : 1;
        const dirY = pLen > 1e-4 ? pz / pLen : 0;
        const pAngle = Math.atan2(pz, px);
        planetUniformArray[planetIdx].set(
          px,
          pz,
          body.agent.orbit.radius || 2.6,
          (body.worldRadius || 0.3) * (body.group.scale.x || 1),
        );
        planetDirAngleArray[planetIdx].set(dirX, dirY, pAngle, 0);
        planetLitArray[planetIdx] = Math.max(ringObj ? ringObj.lit : 0, isHovered);
        planetIdx += 1;
      });
      for (let k = planetIdx; k < MAX_PLANETS; k += 1) {
        planetUniformArray[k].set(0, 0, 0, 0);
        planetDirAngleArray[k].set(1, 0, 0, 0);
        planetLitArray[k] = 0;
      }
      const beltFade = planetIdx > 0 ? orbitFade : 0;
      discUniforms.uPlanetCount.value = planetIdx;
      discUniforms.uStarColor.value.copy(skyUniforms.uSunColour.value);
      discUniforms.uClock.value = clock;
      discUniforms.uTime.value = shaderTime;
      discUniforms.uFade.value = beltFade;
      dustDisc.visible = beltFade > 0.002;

      asteroidUniforms.uClock.value = clock;
      asteroidUniforms.uTime.value = shaderTime;
      asteroidUniforms.uFocal.value = haloUniforms.uFocal.value;
      asteroidUniforms.uPlanetCount.value = planetIdx;
      asteroidUniforms.uStarColor.value.copy(skyUniforms.uSunColour.value);
      asteroidUniforms.uFade.value = beltFade;
      if (asteroidBelt) asteroidBelt.visible = beltFade > 0.002;

      debrisUniforms.uClock.value = clock;
      debrisUniforms.uFocal.value = haloUniforms.uFocal.value;
      debrisUniforms.uPlanetCount.value = planetIdx;
      debrisUniforms.uStarColor.value.copy(skyUniforms.uSunColour.value);
      debrisUniforms.uFade.value = beltFade;
      if (debrisBelt) debrisBelt.visible = beltFade > 0.002;
      if (halos) {
        const position = halos.geometry.getAttribute("position");
        const lit = halos.geometry.getAttribute("aLit");
        if (haloStars.length > 0 && onField) {
          haloStars.forEach((star, i) => {
            if (!star.isConnected) return;
            const world = starWorld(star, clock);
            if (world) position.setXYZ(i, world.x, 0, world.z);
            const litStar =
              typeof isStarHeld === "function"
                ? isStarHeld(star)
                : star.matches(":hover, :focus-within");
            lit.setX(i, litStar ? 1 : 0);
          });
        } else {
          let idx = 0;
          bodiesById.forEach((body) => {
            if (!body.agent.orbit || idx >= position.count) return;
            position.setXYZ(idx, body.group.position.x, body.group.position.y, body.group.position.z);
            lit.setX(idx, hoveredAgentId === body.id ? 1 : 0);
            idx += 1;
          });
        }
        position.needsUpdate = true;
        lit.needsUpdate = true;
      }

      /* 3D Petrova Line: strictly in field view during circle creation/edition or meridian circle hover */
      let activePetrovaIds = [];
      if (onField) {
        const ritualEl =
          typeof document.getElementById === "function"
            ? document.getElementById("circle-form")
            : null;
        const openCircleForm =
          (ritualEl && ritualEl.open ? $("[data-group-create-form]", ritualEl) : null) ||
          $("[data-circle-rename-form]:not([hidden])");
        const previewIds = Array.isArray(circlePreviewMembers)
          ? circlePreviewMembers.filter(Boolean)
          : [];
        const formCheckedIds = openCircleForm
          ? $$("input[name=\"members\"]", openCircleForm)
              .filter((box) => box.checked)
              .map((box) => box.value)
              .filter(Boolean)
          : [];
        if (previewIds.length >= 2) {
          activePetrovaIds = previewIds;
        } else if (formCheckedIds.length >= 2) {
          activePetrovaIds = formCheckedIds;
        } else if (hoveredCircleId) {
          const hoveredCircle = (sceneManifest.circles || []).find(
            (c) => c.id === hoveredCircleId,
          );
          const manifestMembers = hoveredCircle
            ? hoveredCircle.members || hoveredCircle.member_ids
            : null;
          if (Array.isArray(manifestMembers) && manifestMembers.length > 0) {
            activePetrovaIds = manifestMembers;
          }
        }
      }
      const petrovaBodies = onField
        ? activePetrovaIds.map((id) => bodiesById.get(id)).filter((b) => b && b.group.visible)
        : [];
      const stepDt = dt > 0 ? dt : 0.016;
      const easeCurve = (x) => {
        const c = Math.max(0, Math.min(1, x));
        return 0.45 * c + 0.55 * c * c * (3 - 2 * c);
      };
      const smoothBand = (edge0, edge1, x) => {
        const t = Math.max(0, Math.min(1, (x - edge0) / Math.max(1e-5, edge1 - edge0)));
        return t * t * (3 - 2 * t);
      };

      if (!onField) {
        petrovaMix = 0;
        sunPetrovaMix = 0;
        lastPetrovaKey = "";
        lastPetrovaPairs = [];
        for (let i = 0; i < MAX_PETROVA_ARCS; i += 1) {
          const arc = petrovaArcs[i];
          arc.pairKey = "";
          arc.idA = "";
          arc.idB = "";
          arc.isDesired = false;
          arc.inbound = 0;
          arc.head = 0;
          arc.tail = 0;
          arc.fade = 0;
          arc.mesh.visible = false;
          arc.uniforms.uFade.value = 0;
          arc.uniforms.uInbound.value = 0;
          arc.uniforms.uHead.value = 0;
          arc.uniforms.uTail.value = 0;
        }
      } else {
        const petrovaKey = petrovaBodies.map((b) => b.id).join(",");
        if (petrovaBodies.length >= 2 && petrovaKey !== lastPetrovaKey) {
          lastPetrovaKey = petrovaKey;
          const outwardSign = (a, b) => {
            const key = `${a.id}->${b.id}`;
            const existing = petrovaArcs.find((s) => s.pairKey === key);
            if (existing) return existing.sign || 1;
            const pA = a.group.position;
            const pB = b.group.position;
            const dx = pB.x - pA.x;
            const dz = pB.z - pA.z;
            const mx = (pA.x + pB.x) * 0.5;
            const mz = (pA.z + pB.z) * 0.5;
            return mx * -dz + mz * dx >= 0 ? 1 : -1;
          };
          const sunMember = petrovaBodies.find(
            (b) => b.agent.rank === "sun" || b.shape.bodyType === 0,
          );
          if (sunMember) {
            /* Star-to-planet Petrova plumes (Project Hail Mary): each chosen world receives a sweeping arc from the star */
            const orbiters = petrovaBodies.filter((b) => b.id !== sunMember.id);
            lastPetrovaPairs = orbiters.slice(0, MAX_PETROVA_ARCS).map((orbiter) => ({
              key: `${sunMember.id}->${orbiter.id}`,
              idA: sunMember.id,
              idB: orbiter.id,
              sign: 1,
            }));
          } else if (petrovaBodies.length === 2) {
            const bA = petrovaBodies[0];
            const bB = petrovaBodies[1];
            lastPetrovaPairs = [
              {
                key: `${bA.id}->${bB.id}`,
                idA: bA.id,
                idB: bB.id,
                sign: outwardSign(bA, bB),
              },
            ];
          } else {
            const ordered = [...petrovaBodies].sort(
              (a, b) =>
                Math.atan2(a.group.position.z, a.group.position.x) -
                Math.atan2(b.group.position.z, b.group.position.x),
            );
            const pairs = [];
            for (let i = 0; i < ordered.length && i < MAX_PETROVA_ARCS; i += 1) {
              const bA = ordered[i];
              const bB = ordered[(i + 1) % ordered.length];
              pairs.push({
                key: `${bA.id}->${bB.id}`,
                idA: bA.id,
                idB: bB.id,
                sign: outwardSign(bA, bB),
              });
            }
            lastPetrovaPairs = pairs;
          }
        } else if (petrovaBodies.length < 2) {
          lastPetrovaKey = "";
          lastPetrovaPairs = [];
        }

        for (let i = 0; i < MAX_PETROVA_ARCS; i += 1) {
          petrovaArcs[i].isDesired = false;
        }
        for (let pIdx = 0; pIdx < lastPetrovaPairs.length; pIdx += 1) {
          const desired = lastPetrovaPairs[pIdx];
          let slot = petrovaArcs.find((s) => s.pairKey === desired.key);
          if (slot) {
            slot.isDesired = true;
            slot.sign = desired.sign;
            if (slot.tail > 0) {
              slot.inbound = 1;
              slot.head = Math.max(0, slot.head - slot.tail);
              slot.tail = 0;
            }
          } else {
            slot = petrovaArcs.find((s) => s.pairKey === "");
            if (!slot) {
              slot = petrovaArcs
                .filter((s) => !s.isDesired)
                .sort((a, b) => b.tail - a.tail || a.inbound - b.inbound)[0];
            }
            if (slot) {
              slot.pairKey = desired.key;
              slot.idA = desired.idA;
              slot.idB = desired.idB;
              slot.sign = desired.sign;
              slot.isDesired = true;
              slot.inbound = 0;
              slot.head = 0;
              slot.tail = 0;
              slot.fade = 0;
            }
          }
        }

        for (let i = 0; i < MAX_PETROVA_ARCS; i += 1) {
          const arc = petrovaArcs[i];
          if (!arc.pairKey) continue;
          if (arc.isDesired) {
            arc.inbound = Math.min(1, arc.inbound + stepDt / 0.34);
            if (arc.inbound >= 0.88) {
              arc.head = Math.min(1, arc.head + stepDt / 0.36);
            }
            arc.tail = 0;
          } else if (arc.head === 0 && arc.inbound < 0.88) {
            arc.inbound = Math.max(0, arc.inbound - stepDt / 0.28);
            arc.tail = 0;
            if (arc.inbound <= 0.002) {
              arc.pairKey = "";
              arc.idA = "";
              arc.idB = "";
              arc.inbound = 0;
              arc.head = 0;
              arc.tail = 0;
              arc.fade = 0;
              arc.mesh.visible = false;
              arc.uniforms.uFade.value = 0;
              arc.uniforms.uInbound.value = 0;
              arc.uniforms.uHead.value = 0;
              arc.uniforms.uTail.value = 0;
            }
          } else {
            arc.inbound = Math.min(1, arc.inbound + stepDt / 0.34);
            arc.head = Math.min(1, arc.head + stepDt / 0.36);
            arc.tail = Math.min(1, arc.tail + stepDt / 0.55);
            if (arc.tail >= 0.998 || arc.tail >= arc.head - 0.002) {
              arc.pairKey = "";
              arc.idA = "";
              arc.idB = "";
              arc.inbound = 0;
              arc.head = 0;
              arc.tail = 0;
              arc.fade = 0;
              arc.mesh.visible = false;
              arc.uniforms.uFade.value = 0;
              arc.uniforms.uInbound.value = 0;
              arc.uniforms.uHead.value = 0;
              arc.uniforms.uTail.value = 0;
            }
          }
        }

        const sunArrived =
          lastPetrovaPairs.length > 0 &&
          petrovaArcs.some((a) => a.isDesired && a.inbound >= 0.85);
        if (sunArrived) {
          sunPetrovaMix = Math.min(1, sunPetrovaMix + stepDt / 0.36);
        } else {
          sunPetrovaMix = Math.max(0, sunPetrovaMix - stepDt / 0.55);
        }
      }

      bodiesById.forEach((b) => {
        b.bodyUniforms.uPetrovaContactA.value.set(0, 0, 0, 0);
        b.bodyUniforms.uPetrovaContactB.value.set(0, 0, 0, 0);
      });
      const assignPetrovaContact = (body, dX, dY, fade) => {
        if (fade <= 0.001) return;
        const modeVal = body.shape.bodyType === 0 ? 0.5 : 1.0;
        const cA = body.bodyUniforms.uPetrovaContactA.value;
        const cB = body.bodyUniforms.uPetrovaContactB.value;
        if (cA.w <= 0.001) {
          cA.set(dX, dY, modeVal, fade);
        } else if (cB.w <= 0.001) {
          cB.set(dX, dY, modeVal, fade);
        } else if (fade > cA.w) {
          cA.set(dX, dY, modeVal, fade);
        } else if (fade > cB.w) {
          cB.set(dX, dY, modeVal, fade);
        }
      };

      const sunContactW = easeCurve(sunPetrovaMix) * intro;
      let maxArcFade = sunPetrovaMix;
      for (let i = 0; i < MAX_PETROVA_ARCS; i += 1) {
        const arc = petrovaArcs[i];
        if (!onField || !arc.pairKey) {
          arc.mesh.visible = false;
          arc.uniforms.uFade.value = 0;
          arc.uniforms.uInbound.value = 0;
          arc.uniforms.uHead.value = 0;
          arc.uniforms.uTail.value = 0;
          continue;
        }
        const bodyA = bodiesById.get(arc.idA);
        const bodyB = bodiesById.get(arc.idB);
        if (!bodyA || !bodyB || !bodyA.group.visible || !bodyB.group.visible) {
          arc.pairKey = "";
          arc.idA = "";
          arc.idB = "";
          arc.inbound = 0;
          arc.head = 0;
          arc.tail = 0;
          arc.fade = 0;
          arc.mesh.visible = false;
          arc.uniforms.uFade.value = 0;
          arc.uniforms.uInbound.value = 0;
          arc.uniforms.uHead.value = 0;
          arc.uniforms.uTail.value = 0;
          continue;
        }
        const pA = bodyA.group.position;
        const pB = bodyB.group.position;
        const dx = pB.x - pA.x;
        const dy = pB.y - pA.y;
        const dz = pB.z - pA.z;
        const span = Math.max(0.001, Math.hypot(dx, dy, dz));

        /* Compute the 3D Bezier control arch first, then anchor endpoints on each body's camera-plane limb
         * directly along the ray toward the control point so the curve arrives normal to the sphere with zero gap */
        const rA =
          bodyA.worldRadius *
          (bodyA.shape.bodyType === 0 ? 0.822 : 0.82) *
          (bodyA.group.scale.x || 1);
        const rB =
          bodyB.worldRadius *
          (bodyB.shape.bodyType === 0 ? 0.822 : 0.82) *
          (bodyB.group.scale.x || 1);
        const camDx = dx * camRight.x + dy * camRight.y + dz * camRight.z;
        const camDy = dx * camUp.x + dy * camUp.y + dz * camUp.z;
        const camSpan = Math.hypot(camDx, camDy);
        const ux = camSpan > 1e-4 ? camDx / camSpan : 1;
        const uy = camSpan > 1e-4 ? camDy / camSpan : 0;
        const sign = arc.sign || 1;
        const px = -uy * sign;
        const py = ux * sign;

        const baseTrimSpan = Math.max(0.25, span - rA - rB);
        const bow = Math.max(0.18, baseTrimSpan * 0.24);
        const lift = Math.max(0.08, span * 0.08);
        const centerMidX = (pA.x + pB.x) * 0.5;
        const centerMidY = (pA.y + pB.y) * 0.5;
        const centerMidZ = (pA.z + pB.z) * 0.5;
        const perpWorldX = camRight.x * px + camUp.x * py;
        const perpWorldY = camRight.y * px + camUp.y * py;
        const perpWorldZ = camRight.z * px + camUp.z * py;
        const ctrlX = centerMidX + perpWorldX * bow;
        const ctrlY = Math.max(0.06, centerMidY + perpWorldY * bow + lift);
        const ctrlZ = centerMidZ + perpWorldZ * bow;

        const toCtrlAx = (ctrlX - pA.x) * camRight.x + (ctrlY - pA.y) * camRight.y + (ctrlZ - pA.z) * camRight.z;
        const toCtrlAy = (ctrlX - pA.x) * camUp.x + (ctrlY - pA.y) * camUp.y + (ctrlZ - pA.z) * camUp.z;
        const lenCtrlA = Math.hypot(toCtrlAx, toCtrlAy);
        const dAx = lenCtrlA > 1e-4 ? toCtrlAx / lenCtrlA : ux;
        const dAy = lenCtrlA > 1e-4 ? toCtrlAy / lenCtrlA : uy;

        const toCtrlBx = (ctrlX - pB.x) * camRight.x + (ctrlY - pB.y) * camRight.y + (ctrlZ - pB.z) * camRight.z;
        const toCtrlBy = (ctrlX - pB.x) * camUp.x + (ctrlY - pB.y) * camUp.y + (ctrlZ - pB.z) * camUp.z;
        const lenCtrlB = Math.hypot(toCtrlBx, toCtrlBy);
        const dBx = lenCtrlB > 1e-4 ? toCtrlBx / lenCtrlB : -ux;
        const dBy = lenCtrlB > 1e-4 ? toCtrlBy / lenCtrlB : -uy;

        const startX = pA.x + (camRight.x * dAx + camUp.x * dAy) * rA;
        const startY = pA.y + (camRight.y * dAx + camUp.y * dAy) * rA;
        const startZ = pA.z + (camRight.z * dAx + camUp.z * dAy) * rA;
        const endX = pB.x + (camRight.x * dBx + camUp.x * dBy) * rB;
        const endY = pB.y + (camRight.y * dBx + camUp.y * dBy) * rB;
        const endZ = pB.z + (camRight.z * dBx + camUp.z * dBy) * rB;

        const trimDx = endX - startX;
        const trimDy = endY - startY;
        const trimDz = endZ - startZ;
        const trimSpan = Math.max(0.25, Math.hypot(trimDx, trimDy, trimDz));

        const uInboundVal = easeCurve(arc.inbound);
        const uHeadVal = easeCurve(arc.head);
        const uTailVal = easeCurve(arc.tail);
        const emerge = Math.min(1, Math.max(arc.inbound, arc.head) / 0.18);
        const drainEnv = Math.min(1, (1 - arc.tail) / 0.22);
        const activeSpan = Math.max(arc.inbound * (1 - arc.tail), Math.max(0, arc.head - arc.tail));
        const spanEnv = Math.min(1, activeSpan / 0.14);
        const arcFade = (0.04 + 0.96 * emerge * spanEnv) * drainEnv * intro;
        arc.fade = arcFade;
        if (arcFade > maxArcFade) maxArcFade = arcFade;

        if (bodyA.shape.bodyType === 0) {
          lastSunContactDir.x = dAx;
          lastSunContactDir.y = dAy;
          assignPetrovaContact(bodyA, dAx, dAy, sunContactW);
        } else {
          const wA =
            Math.max(0.35 * smoothBand(0.55, 0.98, uInboundVal), smoothBand(0.0, 0.5, uHeadVal)) *
            (1 - smoothBand(0.0, 0.55, uTailVal)) *
            intro;
          assignPetrovaContact(bodyA, dAx, dAy, wA);
        }
        if (bodyB.shape.bodyType === 0) {
          lastSunContactDir.x = dBx;
          lastSunContactDir.y = dBy;
          assignPetrovaContact(bodyB, dBx, dBy, sunContactW);
        } else {
          const wB =
            Math.max(0.22 * smoothBand(0.05, 0.45, uInboundVal), smoothBand(0.42, 0.98, uHeadVal)) *
            (1 - smoothBand(0.45, 0.98, uTailVal)) *
            intro;
          assignPetrovaContact(bodyB, dBx, dBy, wB);
        }

        arc.uniforms.uStart.value.set(startX, startY, startZ);
        arc.uniforms.uEnd.value.set(endX, endY, endZ);
        arc.uniforms.uControl.value.set(ctrlX, ctrlY, ctrlZ);
        arc.uniforms.uCamPos.value.copy(camera.position);
        arc.uniforms.uWidth.value = Math.min(0.48, Math.max(0.28, trimSpan * 0.125));
        arc.uniforms.uArcLen.value = trimSpan * 1.08;
        arc.uniforms.uColA.value.copy(bodyA.bodyUniforms.uColour.value);
        arc.uniforms.uColB.value.copy(bodyB.bodyUniforms.uColour.value);
        arc.uniforms.uTime.value = shaderTime;
        arc.uniforms.uActivity.value = Math.max(bodyA.activeMix, bodyB.activeMix);
        arc.uniforms.uInbound.value = uInboundVal;
        arc.uniforms.uHead.value = uHeadVal;
        arc.uniforms.uTail.value = uTailVal;
        arc.uniforms.uFade.value = arcFade;
        arc.mesh.visible = arcFade > 0.003;
      }
      if (
        onField &&
        sunRef &&
        sunContactW > 0.001 &&
        sunRef.bodyUniforms.uPetrovaContactA.value.w <= 0.001
      ) {
        assignPetrovaContact(sunRef, lastSunContactDir.x, lastSunContactDir.y, sunContactW);
      }
      petrovaMix = maxArcFade;
      bodiesById.forEach((b) => {
        const hasPetrova =
          b.bodyUniforms.uPetrovaContactA.value.w > 0.001 ||
          b.bodyUniforms.uPetrovaContactB.value.w > 0.001;
        const hasStateHalo =
          b.activeMix > 0.002 ||
          b.toolPulse > 0.002 ||
          b.speakGlow > 0.002 ||
          b.holdMix > 0.002 ||
          b.errorMix > 0.002;
        const needMaxR = hasPetrova ? 1.39 : hasStateHalo ? 1.38 : b.baseMaxR;
        b.bodyUniforms.uMaxR.value = Math.max(b.baseMaxR, needMaxR);
      });

      if (hasPreviewViewport) {
        skyUniforms.uUseSkyCache.value = 0;
        skyUniforms.uSkyCacheTex.value = null;
        if (typeof renderer.setScissorTest === "function") renderer.setScissorTest(false);
        if (typeof renderer.setViewport === "function") {
          renderer.setViewport(0, 0, frame.width, frame.height);
        }
        renderer.setClearColor(0x000000, 1);
        renderer.clear();
        if (previewViewport.sw > 0 && previewViewport.sh > 0) {
          if (typeof renderer.setViewport === "function") {
            renderer.setViewport(
              previewViewport.vx,
              previewViewport.vyBottom,
              previewViewport.vw,
              previewViewport.vh,
            );
          }
          if (typeof renderer.setScissor === "function") {
            renderer.setScissor(
              previewViewport.sx,
              previewViewport.syBottom,
              previewViewport.sw,
              previewViewport.sh,
            );
          }
          if (typeof renderer.setScissorTest === "function") renderer.setScissorTest(true);
          renderer.setClearColor(0x09090b, 1);
          renderer.render(scene, camera);
        }
        if (typeof renderer.setScissorTest === "function") renderer.setScissorTest(false);
        if (typeof renderer.setViewport === "function") {
          renderer.setViewport(0, 0, frame.width, frame.height);
        }
        renderer.setClearColor(0x000000, 0);
      } else {
        if (typeof renderer.setScissorTest === "function") renderer.setScissorTest(false);
        if (typeof renderer.setViewport === "function") {
          renderer.setViewport(0, 0, frame.width, frame.height);
        }
        renderer.setClearColor(0x000000, 0);
        if (skyCacheTarget && skyCacheScene) {
          const sp = skyUniforms.uSunPos.value;
          const sc = skyUniforms.uSunColour.value;
          const cp = camera.position;
          const skyKey = `${camForward.x.toFixed(3)},${camForward.y.toFixed(3)},${camForward.z.toFixed(3)}|${Math.round(cp.x)},${Math.round(cp.y)},${Math.round(cp.z)}|${Math.round(sp.x)},${Math.round(sp.y)},${Math.round(sp.z)}|${sc.r.toFixed(3)},${sc.g.toFixed(3)},${sc.b.toFixed(3)}|${skyFieldFade.toFixed(3)}`;
          if (skyKey !== lastSkyCacheKey || now - lastSkyCacheStamp >= 300) {
            lastSkyCacheKey = skyKey;
            lastSkyCacheStamp = now;
            skyUniforms.uUseSkyCache.value = 0;
            skyUniforms.uSkyCacheTex.value = null;
            skyUniforms.uIntro.value = 1;
            renderer.setRenderTarget(skyCacheTarget);
            renderer.clear();
            renderer.render(skyCacheScene, camera);
            renderer.setRenderTarget(null);
            skyUniforms.uIntro.value = intro;
            skyUniforms.uSkyCacheTex.value = skyCacheTarget.texture;
          }
          skyUniforms.uUseSkyCache.value = 1;
        }
        renderer.render(scene, camera);
      }
      if (!view.ready) {
        view.ready = true;
        canvas.setAttribute("data-ready", "");
      }
      return true;
    }

    /** Where a 3D world point shows on the stars' layer, and how large a body is. */
    function project(world, diameter) {
      if (!frame.stars || frame.stars.width === 0 || frame.stars.height === 0) return null;
      sample.set(world.x, world.y || 0, world.z);
      const at = onPage(sample);
      if (scratch.z > 1) return { behind: true };
      const distance = camera.position.distanceTo(sample);
      const perUnit = frame.height / (2 * Math.tan((camera.fov * Math.PI) / 360) * Math.max(distance, 0.1));
      return {
        behind: false,
        x: ((at.x - frame.stars.left) / frame.stars.width) * 100,
        y: ((at.y - frame.stars.top) / frame.stars.height) * 100,
        depth: Math.min(1, Math.max(0, 0.5 + (rig.distance - distance) / (2 * view.extent))),
        px: Math.min(280, Math.max(6, diameter * perUnit)),
      };
    }

    /**
     * Asynchronously pre-compile all 13 procedural GLSL shader programs (`SKY`, `CORONA`, `DISC`,
     * `RING`, `ASTEROID`, `DEBRIS`, `BODY_STAR`, `BODY_RINGED`, `BODY_GAS`, `BODY_ROCKY`,
     * `BODY_MOON`, `PETROVA`, `HALO`) via `renderer.compileAsync` (`KHR_parallel_shader_compile`),
     * including lightweight warm-up proxies for any shader absent from the current view
     * (e.g., `/login` or an empty crew).
     */
    async function warmShaders(onProgress) {
      const report = typeof onProgress === "function" ? onProgress : () => {};
      syncScene();

      const tempDisposables = [];
      let ringTarget = rings.length > 0 ? rings[0].mesh : null;
      if (!ringTarget) {
        const warmRingGeo = new THREE.RingGeometry(0.9, 1.1, 8, 1);
        const warmRingMat = veil(
          RING_VERTEX,
          RING_FRAGMENT,
          {
            uRadius: { value: 2.6 },
            uPhase: { value: 0 },
            uPeriod: { value: 600 },
            uBodies: { value: 1 },
            uClock: { value: 0 },
            uLit: { value: 0 },
            uFade: { value: 0 },
            uInk: ink,
          },
          false,
          THREE.DoubleSide,
        );
        ringTarget = new THREE.Mesh(warmRingGeo, warmRingMat);
        tempDisposables.push({ geometry: warmRingGeo, material: warmRingMat });
      }

      const bodyTargets = [null, null, null, null, null];
      for (const body of bodiesById.values()) {
        if (body && body.impostorMesh && body.bodyUniforms) {
          const bt = body.bodyUniforms.uBodyType?.value;
          if (bt >= 0 && bt <= 3 && !bodyTargets[bt]) {
            bodyTargets[bt] = body.impostorMesh;
          }
        }
        if (
          !bodyTargets[4] &&
          Array.isArray(body?.moonMeshes) &&
          body.moonMeshes.length > 0 &&
          body.moonMeshes[0]?.mesh
        ) {
          bodyTargets[4] = body.moonMeshes[0].mesh;
        }
      }

      const makeWarmBodyUniforms = (bodyType) => ({
        uNoiseTex: { value: noiseTex },
        uMaxR: { value: bodyType === 0 ? 1.58 : bodyType === 1 ? 1.68 : bodyType === 4 ? 1.05 : 1.16 },
        uBodyType: { value: bodyType },
        uHoop: { value: bodyType === 1 ? 1 : 0 },
        uColour: { value: colourOf(180, 0.6, 0.64) },
        uDeep: { value: colourOf(180, 0.6, 0.32) },
        uInk: ink,
        uSunDir: { value: new THREE.Vector3(-0.64, 0.48, 0.6) },
        uSunColour: { value: skyUniforms.uSunColour.value.clone() },
        uEclipse: { value: 1 },
        uViewDir: { value: new THREE.Vector3(0, 0, -1) },
        uCamRight: { value: new THREE.Vector3(1, 0, 0) },
        uCamUp: { value: new THREE.Vector3(0, 1, 0) },
        uTime: { value: 0 },
        uSpinPhase: { value: 0.001 },
        uWarmth: { value: 0.5 },
        uEnergy: { value: 0.5 },
        uRigor: { value: 0.5 },
        uShade: { value: 0.6 },
        uTilt: { value: 0 },
        uStateMix: { value: new THREE.Vector4(0, 0, 0, 0) },
        uAuxMix: { value: new THREE.Vector4(0, 0, 0, 0) },
        uPetrovaContactA: { value: new THREE.Vector4(0, 0, 0, 0) },
        uPetrovaContactB: { value: new THREE.Vector4(0, 0, 0, 0) },
        uFade: { value: 1 },
      });

      for (let bt = 0; bt < bodyTargets.length; bt += 1) {
        if (!bodyTargets[bt]) {
          const warmBodyMat = veil(
            BODY_VERTEX,
            bodyFragmentForType(bt),
            makeWarmBodyUniforms(bt),
            false,
            THREE.FrontSide,
          );
          bodyTargets[bt] = new THREE.Mesh(sharedImpostorGeo, warmBodyMat);
          tempDisposables.push({ geometry: null, material: warmBodyMat });
        }
      }

      let haloTarget = halos;
      if (!haloTarget) {
        const warmHaloGeo = new THREE.BufferGeometry();
        warmHaloGeo.setAttribute("position", new THREE.BufferAttribute(new Float32Array(3), 3));
        warmHaloGeo.setAttribute("aColour", new THREE.BufferAttribute(new Float32Array([1, 1, 1]), 3));
        warmHaloGeo.setAttribute("aSize", new THREE.BufferAttribute(new Float32Array([0.72]), 1));
        warmHaloGeo.setAttribute("aPhase", new THREE.BufferAttribute(new Float32Array([0]), 1));
        warmHaloGeo.setAttribute("aLit", new THREE.BufferAttribute(new Float32Array([0]), 1));
        const warmHaloMat = veil(HALO_VERTEX, HALO_FRAGMENT, haloUniforms);
        haloTarget = new THREE.Points(warmHaloGeo, warmHaloMat);
        tempDisposables.push({ geometry: warmHaloGeo, material: warmHaloMat });
      }

      let asteroidTarget = asteroidBelt;
      if (!asteroidTarget) {
        const warmRockGeo = sharedRockGeo.clone();
        const InstAttr = THREE.InstancedBufferAttribute || THREE.BufferAttribute;
        warmRockGeo.setAttribute("aOrbit", new InstAttr(new Float32Array([3.2, 0, 0, 0.015]), 4));
        warmRockGeo.setAttribute("aSeed", new InstAttr(new Float32Array([0.1, 0.2, 0.3, 0.5]), 4));
        const warmAsteroidMat = veil(
          ASTEROID_VERTEX,
          ASTEROID_FRAGMENT,
          asteroidUniforms,
          true,
          THREE.FrontSide,
        );
        asteroidTarget = new THREE.InstancedMesh(warmRockGeo, warmAsteroidMat, 1);
        tempDisposables.push({ geometry: warmRockGeo, material: warmAsteroidMat });
      }

      let debrisTarget = debrisBelt;
      if (!debrisTarget) {
        const warmDebGeo = new THREE.BufferGeometry();
        warmDebGeo.setAttribute("position", new THREE.BufferAttribute(new Float32Array(3), 3));
        warmDebGeo.setAttribute("aOrbit", new THREE.BufferAttribute(new Float32Array([3.2, 0, 0, 0.03]), 4));
        warmDebGeo.setAttribute("aSeed", new THREE.BufferAttribute(new Float32Array([0.2, 0.7]), 2));
        const warmDebMat = veil(DEBRIS_VERTEX, DEBRIS_FRAGMENT, debrisUniforms, false);
        debrisTarget = new THREE.Points(warmDebGeo, warmDebMat);
        tempDisposables.push({ geometry: warmDebGeo, material: warmDebMat });
      }

      const petrovaTarget = petrovaArcs.length > 0 ? petrovaArcs[0].mesh : null;
      const entries = [
        { target: skyBackdrop, weight: 10, label: "Igniting deep sky…" },
        { target: corona, weight: 3, label: "Igniting deep sky…" },
        { target: dustDisc, weight: 14, label: "Weaving orbital dust…" },
        { target: ringTarget, weight: 4, label: "Weaving orbital dust…" },
        { target: asteroidTarget, weight: 6, label: "Scattering asteroid belt…" },
        { target: debrisTarget, weight: 5, label: "Scattering asteroid belt…" },
        { target: bodyTargets[0], weight: 6, label: "Forging celestial bodies…" },
        { target: bodyTargets[1], weight: 5, label: "Forging celestial bodies…" },
        { target: bodyTargets[2], weight: 5, label: "Forging celestial bodies…" },
        { target: bodyTargets[3], weight: 5, label: "Forging celestial bodies…" },
        { target: bodyTargets[4], weight: 2, label: "Forging celestial bodies…" },
        { target: petrovaTarget, weight: 8, label: "Tuning resonance arcs…" },
        { target: haloTarget, weight: 3, label: "Tuning resonance arcs…" },
      ].filter((entry) => Boolean(entry.target));

      const warmScene = typeof THREE.Scene === "function" ? new THREE.Scene() : null;

      const warmDrawOne = (target) => {
        if (!warmScene || !target || !target.geometry || !target.material) return;
        let proxy = null;
        if (target.isInstancedMesh && typeof THREE.InstancedMesh === "function") {
          proxy = new THREE.InstancedMesh(target.geometry, target.material, 1);
          if (typeof THREE.Matrix4 === "function" && typeof proxy.setMatrixAt === "function") {
            proxy.setMatrixAt(0, new THREE.Matrix4());
          }
        } else if (target.isPoints && typeof THREE.Points === "function") {
          proxy = new THREE.Points(target.geometry, target.material);
        } else {
          proxy = new THREE.Mesh(target.geometry, target.material);
        }
        proxy.frustumCulled = false;
        warmScene.add(proxy);
        try {
          if (typeof renderer.setRenderTarget === "function") renderer.setRenderTarget(null);
          if (typeof renderer.setViewport === "function") renderer.setViewport(0, 0, 1, 1);
          if (typeof renderer.setScissor === "function") renderer.setScissor(0, 0, 1, 1);
          if (typeof renderer.setScissorTest === "function") renderer.setScissorTest(true);
          renderer.render(warmScene, camera);
        } finally {
          warmScene.remove(proxy);
        }
      };

      const savedSkyIntro = skyUniforms.uIntro.value;
      const savedSkyCacheTex = skyUniforms.uSkyCacheTex.value;
      const savedUseSkyCache = skyUniforms.uUseSkyCache.value;
      skyUniforms.uSkyCacheTex.value = null;
      skyUniforms.uUseSkyCache.value = 0;
      try {
        const totalWeight = entries.reduce((sum, entry) => sum + entry.weight, 0) || 1;
        let doneWeight = 0;
        const pending = new Set(entries);
        const currentLabel = () => {
          for (const entry of pending) {
            return entry.label;
          }
          return "Tuning resonance arcs…";
        };
        const basePct = () => 20 + (doneWeight / totalWeight) * 68;

        report(20, currentLabel());

        if (typeof renderer.compileAsync === "function") {
          let compiling = true;
          let lastStepAt = orreryNowMs();
          const glide = () => {
            if (!compiling) return;
            const elapsed = Math.max(0, orreryNowMs() - lastStepAt);
            const eased = 1 - Math.exp(-elapsed / 650);
            const floorPct = basePct();
            const ceilingPct = Math.min(86.5, floorPct + 14);
            report(floorPct + (ceilingPct - floorPct) * eased, currentLabel());
            if (typeof requestAnimationFrame === "function") {
              requestAnimationFrame(glide);
            }
          };
          if (typeof requestAnimationFrame === "function") {
            requestAnimationFrame(glide);
          }
          try {
            if (typeof renderer.setRenderTarget === "function") renderer.setRenderTarget(null);
            // Dispatch all 13 default-framebuffer ("srgb") GLSL compilations concurrently so
            // ANGLE's KHR_parallel_shader_compile worker pool compiles across all CPU cores,
            // plus skyCacheScene ("srgb-linear") when sky caching is active.
            const compileJobs = entries.map((entry) =>
              renderer.compileAsync(entry.target, camera, scene).then(() => {
                pending.delete(entry);
                doneWeight += entry.weight;
                lastStepAt = orreryNowMs();
                report(basePct(), currentLabel());
              }),
            );
            if (skyCacheTarget && skyCacheScene && typeof renderer.setRenderTarget === "function") {
              renderer.setRenderTarget(skyCacheTarget);
              try {
                compileJobs.push(renderer.compileAsync(skyCacheScene, camera, skyCacheScene));
              } finally {
                renderer.setRenderTarget(null);
              }
            }
            await Promise.all(compileJobs);
          } finally {
            compiling = false;
          }
        } else if (typeof renderer.compile === "function") {
          if (typeof renderer.setRenderTarget === "function") renderer.setRenderTarget(null);
          for (const entry of entries) {
            report(basePct(), entry.label);
            await nextOrreryFrame();
            renderer.compile(entry.target, camera, scene);
            pending.delete(entry);
            doneWeight += entry.weight;
            report(basePct(), currentLabel());
          }
          if (skyCacheTarget && skyCacheScene && typeof renderer.setRenderTarget === "function") {
            renderer.setRenderTarget(skyCacheTarget);
            try {
              renderer.compile(skyCacheScene, camera, skyCacheScene);
            } finally {
              renderer.setRenderTarget(null);
            }
          }
        }

        // Finalize D3D11/ANGLE InputLayouts & PSOs with 1x1 default-framebuffer ("srgb") draws
        // behind the opaque loader veil so every draw hits the compileAsync program cache.
        skyUniforms.uIntro.value = 1;
        report(89, "Tuning resonance arcs…");
        let lastYieldAt = orreryNowMs();
        for (let i = 0; i < entries.length; i += 1) {
          warmDrawOne(entries[i].target);
          report(89 + ((i + 1) / Math.max(1, entries.length)) * 6, "Tuning resonance arcs…");
          if (i + 1 < entries.length && orreryNowMs() - lastYieldAt >= 12) {
            await nextOrreryFrame();
            lastYieldAt = orreryNowMs();
          }
        }
        report(95, "Tuning resonance arcs…");
      } finally {
        skyUniforms.uIntro.value = savedSkyIntro;
        skyUniforms.uSkyCacheTex.value = savedSkyCacheTex;
        skyUniforms.uUseSkyCache.value = savedUseSkyCache;
        if (typeof renderer.setRenderTarget === "function") renderer.setRenderTarget(null);
        if (typeof renderer.setScissorTest === "function") renderer.setScissorTest(false);
        if (typeof renderer.setViewport === "function") {
          renderer.setViewport(0, 0, frame.width || canvas.width || 1, frame.height || canvas.height || 1);
        }
        if (typeof renderer.setClearColor === "function") renderer.setClearColor(0x000000, 0);
        if (typeof renderer.clear === "function") renderer.clear();
        for (const temp of tempDisposables) {
          if (temp.geometry && typeof temp.geometry.dispose === "function") {
            temp.geometry.dispose();
          }
          if (temp.material && typeof temp.material.dispose === "function") {
            temp.material.dispose();
          }
        }
      }
    }

    return {
      paint,
      warmShaders,
      project,
      projectionSig() {
        const s = frame.stars;
        const f = frame.field;
        const cp = camera.position;
        const rt = rig.target;
        let bSig = "";
        bodiesById.forEach((b) => {
          if (b.group.visible) {
            const gp = b.group.position;
            bSig += `|${b.id}:${gp.x.toFixed(4)},${gp.y.toFixed(4)},${gp.z.toFixed(4)},${(b.group.scale.x || 1).toFixed(4)}`;
          }
        });
        return `${crewKey}|${f ? f.left : 0},${f ? f.top : 0},${frame.width}x${frame.height}|${s ? s.left : 0},${s ? s.top : 0},${s ? s.width : 0}x${s ? s.height : 0}|${frame.shiftX},${frame.shiftY}|${cp.x.toFixed(4)},${cp.y.toFixed(4)},${cp.z.toFixed(4)}|${rt.x.toFixed(4)},${rt.y.toFixed(4)},${rt.z.toFixed(4)}${bSig}`;
      },
      agentWorld(agentId) {
        const body = bodiesById.get(agentId);
        if (!body) return null;
        return {
          x: body.group.position.x,
          y: body.group.position.y,
          z: body.group.position.z,
          diameter: body.diameter * (body.group.scale.x || 1),
        };
      },
      cameraState() {
        return {
          position: { x: camera.position.x, y: camera.position.y, z: camera.position.z },
          target: { x: rig.target.x, y: rig.target.y, z: rig.target.z },
          aim: { x: rig.aim.x, y: rig.aim.y, z: rig.aim.z },
          distance: rig.distance,
        };
      },
      /** Fly toward a world point while the server answers (a star was picked). */
      lean(world, agentId) {
        hoveredAgentId = null;
        for (const ring of rings) {
          ring.goal = 0;
        }
        if (agentId && bodiesById.has(agentId)) {
          pendingFlight = { mode: "intimate", viewId: agentId };
          return;
        }
        if (world) rig.aim.set(world.x, world.y || 0, world.z);
        rig.leanGoal = 0.42;
      },
      settle() {
        pendingFlight = null;
        hoveredAgentId = null;
        hoveredCircleId = null;
        for (const ring of rings) {
          ring.goal = 0;
          ring.lit = 0;
          ring.uniforms.uLit.value = 0;
        }
        if (cosmosData("data-view") === "field") {
          rig.aim.set(0, 0, 0);
          rig.azimuthGoal = 0;
          rig.elevationGoal = restElevation;
          rig.leanGoal = 1;
        }
      },
      lightRing(index, lit) {
        for (const ring of rings) {
          if (index === null || index === undefined || ring.index === index) {
            ring.goal = lit ? 1 : 0;
          }
        }
        followOrbit();
      },
      lightCircle(circleId, lit) {
        if (lit) {
          hoveredCircleId = circleId || null;
        } else if (!circleId || hoveredCircleId === circleId) {
          hoveredCircleId = null;
        }
        followOrbit();
      },
      previewCircle(memberIds) {
        circlePreviewMembers = Array.isArray(memberIds) ? memberIds.map(String) : null;
        followOrbit();
      },
      previewCouncil(memberIds) {
        councilPreviewMembers =
          Array.isArray(memberIds) && memberIds.length > 0 ? memberIds.map(String) : null;
        frame.dirty = true;
        followOrbit();
      },
      setPresence(agentId, presenceStr) {
        const body = bodiesById.get(agentId);
        if (!body) return;
        const nextCode = stateCodeOf(presenceStr);
        if (nextCode === 4 && body.stateCode !== 4) {
          body.toolImpulse = 1.0;
        }
        body.stateCode = nextCode;
        followOrbit();
      },
      pulseBody(agentId, strength = 1) {
        const body = bodiesById.get(agentId);
        if (body) {
          const boost = Math.min(1, Math.max(0.2, Number(strength) || 1) * 0.45);
          body.speakPulseTarget = Math.min(
            1,
            Math.max(body.speakPulseTarget || 0, 0.42 + boost * 0.58),
          );
        }
        followOrbit();
      },
      isActive: computeIsActive,
      previewGenesis(spec) {
        frame.dirty = true;
        if (!spec) {
          if (genesisPreviewBody) {
            bodiesGroup.remove(genesisPreviewBody.group);
            disposeTree(genesisPreviewBody.group);
            genesisPreviewBody = null;
          }
          if (genesisState) {
            const wasEdit = genesisState.mode === "edit";
            genesisState = null;
            view.lastMode = "";
            if (wasEdit) crewKey = "";
            followOrbit();
          }
          return;
        }
        if (spec.mode === "create") {
          genesisState = spec;
          const rank = spec.rank === "sun" ? "sun" : "orbiter";
          const diam = rank === "sun" ? 1.4 : 0.72;
          const morphSeed = spec.morphSeed || spec.seed || "genesis";
          if (!genesisPreviewBody || genesisPreviewBody.agent.rank !== rank) {
            if (genesisPreviewBody) {
              bodiesGroup.remove(genesisPreviewBody.group);
              disposeTree(genesisPreviewBody.group);
            }
            genesisPreviewBody = buildCelestialBody({
              id: "__genesis_preview__",
              name: "",
              title: "",
              rank,
              seed: morphSeed,
              hue: spec.hue ?? 180,
              energy: spec.energy ?? 0.5,
              warmth: spec.warmth ?? 0.5,
              rigor: spec.rigor ?? 0.5,
              state: "",
              diameter: diam,
              hoop: false,
              orbit: null,
            });
            bodiesGroup.add(genesisPreviewBody.group);
          } else {
            applyBodyMorphology(genesisPreviewBody, { ...spec, morphSeed });
          }
          if (rank === "sun") {
            const hue = spec.hue ?? 180;
            const sat = 0.35 + (spec.warmth ?? 0.5) * 0.5;
            skyUniforms.uSunColour.value = colourOf(hue, sat, 0.68);
            coronaUniforms.uColour.value = colourOf(hue, sat, 0.76);
          }
          followOrbit();
          return;
        }
        if (!spec.seed) return;
        if (spec.mode === "edit") {
          genesisState = spec;
        }
        let body = bodiesById.get(spec.seed) || null;
        if (!body) {
          bodiesById.forEach((b) => {
            if (!body && b.agent.seed === spec.seed) body = b;
          });
        }
        if (body) {
          applyBodyMorphology(body, spec);
          if (body.agent.rank === "sun") {
            const hue = spec.hue ?? body.agent.hue ?? 200;
            const sat = 0.35 + (spec.warmth ?? body.agent.warmth ?? 0.5) * 0.5;
            skyUniforms.uSunColour.value = colourOf(hue, sat, 0.68);
            coronaUniforms.uColour.value = colourOf(hue, sat, 0.76);
          }
          followOrbit();
        }
      },
    };
  }
