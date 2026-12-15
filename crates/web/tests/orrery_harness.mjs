/**
 * Real `62_orrery.js` and the ring clock of `60_constellation.js` over the vendored Three.js
 * maths, with a fake DOM built from server HTML (read on stdin) and a renderer that only keeps
 * the scene it was asked to draw. Checks that the HTML sigils and the WebGL sky agree.
 */
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { fileURLToPath, pathToFileURL } from "node:url";

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), "..");
const REAL = await import(pathToFileURL(path.join(root, "assets/vendor/three/three.module.js")).href);
let drawn = null;
let lastRendererOpts = null;
let lastPixelRatio = 1;
let lastRenderWidth = 0;
let lastRenderHeight = 0;
let currentRenderTarget = null;
let skyCacheRenders = 0;
let warmOffscreenTargetDraws = 0;
let warmDefaultFramebufferDraws = 0;
let warmCacheMisses = 0;
let clearCalls = 0;
let inFlightCompiles = 0;
let maxConcurrentCompiles = 0;
let lastClearColor = 0;
let lastClearAlpha = 0;
let activeViewport = null;
let activeScissor = null;
let activeScissorTest = false;
let lastMainRenderState = null;
let lastMainCameraDistance = null;
const compiledPrograms = new Set();
const compiledColorSpacePrograms = new Set();
class KeepingRenderer {
  constructor(opts) {
    lastRendererOpts = opts || {};
  }
  setPixelRatio(r) {
    lastPixelRatio = r;
  }
  setClearColor(color, alpha = 1) {
    lastClearColor = color;
    lastClearAlpha = alpha;
  }
  clear() {
    clearCalls += 1;
  }
  setViewport(x, y, w, h) {
    activeViewport = { x, y, w, h };
  }
  setScissor(x, y, w, h) {
    activeScissor = { x, y, w, h };
  }
  setScissorTest(enabled) {
    activeScissorTest = Boolean(enabled);
  }
  getContext() {
    return {};
  }
  getPixelRatio() {
    return lastPixelRatio;
  }
  setSize(w, h) {
    lastRenderWidth = w || 0;
    lastRenderHeight = h || 0;
  }
  setRenderTarget(target) {
    currentRenderTarget = target;
  }
  compile(target) {
    if (!target || typeof target.traverse !== "function") return;
    const cs = currentRenderTarget === null ? "srgb" : "srgb-linear";
    target.traverse((obj) => {
      const mat = obj.material;
      if (mat && mat.vertexShader && mat.fragmentShader) {
        compiledPrograms.add(`${mat.vertexShader}:::${mat.fragmentShader}`);
        compiledColorSpacePrograms.add(`${mat.vertexShader}:::${mat.fragmentShader}:::${cs}`);
      }
    });
  }
  async compileAsync(target) {
    inFlightCompiles += 1;
    if (inFlightCompiles > maxConcurrentCompiles) maxConcurrentCompiles = inFlightCompiles;
    this.compile(target);
    await Promise.resolve();
    inFlightCompiles -= 1;
    return target;
  }
  render(scene, camera) {
    if (currentRenderTarget && currentRenderTarget.texture) {
      if (currentRenderTarget.width === 1 && currentRenderTarget.height === 1) {
        warmOffscreenTargetDraws += 1;
      } else {
        skyCacheRenders += 1;
      }
      scene.traverse((obj) => {
        const uniforms = obj.material && obj.material.uniforms;
        if (!uniforms) return;
        for (const [uName, uSlot] of Object.entries(uniforms)) {
          if (uSlot && uSlot.value === currentRenderTarget.texture) {
            throw new Error(
              `WebGL feedback loop: uniform ${uName} is bound to active RenderTarget texture`,
            );
          }
        }
      });
    } else if (
      activeScissorTest &&
      activeScissor?.w === 1 &&
      activeScissor?.h === 1 &&
      activeViewport?.w === 1 &&
      activeViewport?.h === 1
    ) {
      warmDefaultFramebufferDraws += 1;
      scene.traverse((obj) => {
        const mat = obj.material;
        if (mat && mat.vertexShader && mat.fragmentShader) {
          const key = `${mat.vertexShader}:::${mat.fragmentShader}:::srgb`;
          if (!compiledColorSpacePrograms.has(key)) {
            warmCacheMisses += 1;
            compiledColorSpacePrograms.add(key);
          }
        }
      });
    } else {
      drawn = scene;
      lastMainCameraDistance =
        camera && camera.position ? camera.position.length() : null;
      lastMainRenderState = {
        scissorTest: activeScissorTest,
        scissor: activeScissor ? { ...activeScissor } : null,
        viewport: activeViewport ? { ...activeViewport } : null,
        clearColor: lastClearColor,
        clearAlpha: lastClearAlpha,
      };
    }
  }
}
const THREE = { ...REAL, WebGLRenderer: KeepingRenderer };

function fail(message) {
  console.error(message);
  process.exit(1);
}

function element(attrs, style, rect) {
  const declared = new Map(Object.entries(style));
  const listeners = new Map();
  let styleWriteCount = 0;
  return {
    attrs: { ...attrs },
    isConnected: true,
    get styleWrites() {
      return styleWriteCount;
    },
    resetStyleWrites() {
      styleWriteCount = 0;
    },
    style: {
      getPropertyValue: (name) => declared.get(name) ?? "",
      setProperty: (name, value) => {
        styleWriteCount += 1;
        declared.set(name, String(value));
      },
      removeProperty: (name) => {
        if (declared.has(name)) styleWriteCount += 1;
        declared.delete(name);
      },
    },
    declared,
    getAttribute(name) {
      return name in this.attrs ? this.attrs[name] : null;
    },
    hasAttribute(name) {
      return name in this.attrs;
    },
    setAttribute(name, value) {
      this.attrs[name] = String(value);
    },
    removeAttribute(name) {
      delete this.attrs[name];
    },
    toggleAttribute(name, on) {
      if (on) this.attrs[name] = "";
      else delete this.attrs[name];
    },
    matches: () => false,
    closest: () => null,
    prepend() {},
    addEventListener(type, listener) {
      listeners.set(type, listener);
    },
    dispatch(type, event) {
      listeners.get(type)?.(event);
    },
    getBoundingClientRect: () => rect || { left: 0, top: 0, width: 0, height: 0, right: 0, bottom: 0 },
  };
}

const html = fs.readFileSync(0, "utf8");
const attr = (tag, name) => (tag.match(new RegExp(`${name}="([^"]*)"`)) || [])[1];
/** Inline custom properties, split the way a browser splits them. */
const styleOf = (tag) =>
  Object.fromEntries(
    (attr(tag, "style") || "")
      .split(";")
      .filter((declaration) => declaration.includes(":"))
      .map((declaration) => {
        const at = declaration.indexOf(":");
        return [declaration.slice(0, at).trim(), declaration.slice(at + 1).trim()];
      }),
  );
const tagOf = (pattern) => (html.match(pattern) || [])[0] || fail(`no ${pattern}`);

const fieldTag = tagOf(/<section[^>]*data-field[^>]*>/);
const fieldBox = { left: 240, top: 16, width: 1340, height: 800, right: 1580, bottom: 816 };
const starsBox = { left: 240, top: 16, width: 1100, height: 800, right: 1340, bottom: 816 };
const decodeEntities = (raw) =>
  (raw || "")
    .replace(/&quot;/g, '"')
    .replace(/&amp;/g, "&")
    .replace(/&#39;/g, "'")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">");
const field = element(
  Object.fromEntries(
    ["data-three-module", "data-orrery-elevation", "data-orrery-extent", "data-orrery-scene"].map((n) => [
      n,
      decodeEntities(attr(fieldTag, n)),
    ]),
  ),
  styleOf(fieldTag),
  fieldBox,
);
const constellation = element({}, {}, starsBox);
const starOf = (tag) => {
  const attrs = {};
  for (const name of [
    "data-agent-id",
    "data-agent-state",
    "data-orbit",
    "data-sun",
    "data-ring",
    "data-rings",
    "data-in-view",
  ]) {
    if (tag.includes(`${name}=`) || tag.includes(`${name} `)) attrs[name] = attr(tag, name) ?? "";
  }
  return element(attrs, styleOf(tag));
};
let stars = [...html.matchAll(/<li[^>]*class="star"[^>]*>/g)].map((m) => starOf(m[0]));
let currentView = "field";
let currentViewId = "";
let loginCardMock = null;
let loginMainMock = null;
let genesisDialogMock = null;
let genesisViewportMock = null;
let circleRitualMock = null;
let circleViewportMock = null;
const query = (selector, rootEl) =>
  selector.includes(".star")
    ? stars
    : selector === ".login__card"
      ? loginCardMock
        ? [loginCardMock]
        : []
      : selector === ".login"
        ? loginMainMock
          ? [loginMainMock]
          : []
        : selector === "[data-genesis-dialog][open]"
          ? genesisDialogMock && genesisDialogMock.open
            ? [genesisDialogMock]
            : []
          : selector === "[data-genesis-viewport]"
            ? genesisViewportMock
              ? [genesisViewportMock]
              : []
            : selector === "[data-circle-viewport]"
              ? circleViewportMock
                ? [circleViewportMock]
                : []
              : selector === "[data-field]"
                ? [field]
                : selector === "[data-constellation]"
                  ? rootEl && rootEl !== field
                    ? []
                    : [constellation]
                  : [];

const scope = {
  THREE,
  Math,
  Number,
  parseFloat,
  parseInt,
  Float32Array,
  Uint32Array,
  BigInt,
  Boolean,
  Array,
  Map,
  Set,
  WeakMap,
  Object,
  String,
  JSON,
  window: { devicePixelRatio: 1 },
  document: {
    createElement: () => element({}, {}),
    getElementById: (id) => (id === "circle-form" ? circleRitualMock : null),
  },
  $: (selector, rootEl) => query(selector, rootEl)[0] || null,
  $$: (selector, rootEl) => query(selector, rootEl),
  cosmosData: (name) => (name === "data-view" ? currentView : name === "data-view-id" ? currentViewId : ""),
  followOrbit: () => {},
  starOf: (id) => stars.find((s) => s.getAttribute("data-agent-id") === id) || null,
  cssEscape: (value) => value,
  ResizeObserver: undefined,
  Element: class {},
  getComputedStyle: () => ({ getPropertyValue: (name) => (name === "--ink" ? "#e8ebf7" : "") }),
};
vm.createContext(scope);
const js60 = fs.readFileSync(path.join(root, "src/js/60_constellation.js"), "utf8");
const clock60 = js60.slice(
  js60.indexOf("/* ---- orrery: the script turns"),
  js60.indexOf("function fieldHeld()"),
);
const js62 = fs.readFileSync(path.join(root, "src/js/62_orrery.js"), "utf8");
vm.runInContext(`${clock60}\n${js62}\nthis.exported = { buildOrrery, placeOrbits, starWorld, sigilShape3D, craftPersonaSeed, createOrreryLoaderController, bodyFragmentForType, acquireWebGL2Context };`, scope);
const { buildOrrery, placeOrbits, starWorld, sigilShape3D, craftPersonaSeed, createOrreryLoaderController, bodyFragmentForType, acquireWebGL2Context } = scope.exported;

const sky = buildOrrery(THREE, field);
let frameTime = 16;
function frame(clock) {
  frameTime += 16;
  sky.paint(frameTime, clock);
  placeOrbits(clock, sky);
}
const orbiters = () => stars.filter((star) => star.hasAttribute("data-orbit"));
const at = (star) => ({
  x: parseFloat(star.style.getPropertyValue("--x")),
  y: parseFloat(star.style.getPropertyValue("--y")),
});

/** Every orbiter's sigil is projected from a point of its own ring, through the sky's camera. */
function sigilsRideTheirRings(clock, label) {
  for (const star of orbiters()) {
    const world = starWorld(star, clock);
    if (!world) fail(`${label}: ${star.attrs["data-agent-id"]} has no ring elements`);
    const radius = parseFloat(star.style.getPropertyValue("--ring-r"));
    if (Math.abs(Math.hypot(world.x, world.z) - radius) > 1e-9) fail(`${label}: off its ring`);
    const seen = sky.project(world, 0.72);
    const shown = at(star);
    if (Math.abs(seen.x - shown.x) > 0.01 || Math.abs(seen.y - shown.y) > 0.01) {
      fail(`${label}: ${star.attrs["data-agent-id"]} drawn at ${JSON.stringify(shown)}, ring at ${JSON.stringify(seen)}`);
    }
    const labelAlpha = parseFloat(star.style.getPropertyValue("--label-alpha"));
    if (!Number.isFinite(labelAlpha) || labelAlpha < 0.78 || labelAlpha > 1.0) {
      fail(`${label}: ${star.attrs["data-agent-id"]} missing high-contrast --label-alpha >= 0.78 (${labelAlpha})`);
    }
    const labelShiftY = parseFloat(star.style.getPropertyValue("--label-shift-y"));
    if (!Number.isFinite(labelShiftY) || labelShiftY < 0 || !Number.isInteger(labelShiftY)) {
      fail(`${label}: ${star.attrs["data-agent-id"]} must use positive integer --label-shift-y (${labelShiftY})`);
    }
    const labelShiftX = parseFloat(star.style.getPropertyValue("--label-shift-x"));
    if (!Number.isFinite(labelShiftX) || !Number.isInteger(labelShiftX)) {
      fail(`${label}: ${star.attrs["data-agent-id"]} must use integer --label-shift-x (${labelShiftX})`);
    }
    const starPx = parseFloat(star.style.getPropertyValue("--star-px"));
    if (!Number.isFinite(starPx) || starPx % 2 !== 0) {
      fail(`${label}: ${star.attrs["data-agent-id"]} must snap --star-px to an even integer for sub-pixel-free label anchoring (${starPx})`);
    }
  }
}

/** Every halo the sky draws sits on the world point of the sigil it belongs to. */
function halosFollowTheirSigils(clock, label) {
  let halos = null;
  drawn.traverse((object) => {
    if (object.isPoints && object.geometry.getAttribute("aLit")) halos = object;
  });
  if (!halos) fail(`${label}: no halos drawn`);
  const position = halos.geometry.getAttribute("position");
  orbiters().forEach((star, i) => {
    const world = starWorld(star, clock);
    const offset = Math.hypot(position.getX(i) - world.x, position.getZ(i) - world.z);
    if (offset > 1e-6) fail(`${label}: halo of ${star.attrs["data-agent-id"]} is ${offset} away`);
  });
}

/** Every agent in the roster has a 3D celestial body mesh group in the Three.js scene. */
function findBodyGroups() {
  const groups = new Map();
  drawn.traverse((object) => {
    if (object.userData && typeof object.userData.agentId === "string" && object.userData.isCelestialBody) {
      groups.set(object.userData.agentId, object);
    }
  });
  return groups;
}

for (let i = 0; i < 200; i += 1) frame(0);
sigilsRideTheirRings(0, "rest");
halosFollowTheirSigils(0, "rest");

const initialBodies = findBodyGroups();
if (initialBodies.size !== stars.length) {
  fail(`expected ${stars.length} 3D celestial bodies in scene, got ${initialBodies.size}`);
}
for (const [id, group] of initialBodies.entries()) {
  const imp = group.children.find((c) => c.material?.uniforms?.uBodyType !== undefined);
  if (!imp) fail(`celestial body ${id} missing impostor mesh`);
  const bType = imp.material.uniforms.uBodyType.value;
  const hoopVal = imp.material.uniforms.uHoop.value;
  const maxRVal = imp.material.uniforms.uMaxR.value;
  if (bType === 1) {
    if (hoopVal !== 1 || Math.abs(maxRVal - 1.68) > 1e-4) {
      fail(`ringed body ${id} (uBodyType=1) must have uHoop=1 and uMaxR=1.68, got uHoop=${hoopVal}, uMaxR=${maxRVal}`);
    }
  } else {
    if (hoopVal !== 0 || Math.abs(maxRVal - 1.68) < 1e-4) {
      fail(
        `non-ringed body ${id} (uBodyType=${bType}) must never wear rings (expected uHoop=0, got uHoop=${hoopVal}, uMaxR=${maxRVal})`,
      );
    }
  }
  if (imp.material.fragmentShader.includes("(uBodyType == 1) || (uHoop > 0.5)")) {
    fail("shader: BODY_FRAGMENT must gate hasRing strictly on (uBodyType == 1), never on legacy uHoop");
  }
}

// Advancing the orbital clock moves orbiters along their rings, while pointer drag does not rotate the camera.
// All orbiters rotate synchronously (same angular speed omega = 2*pi/600), so their relative angles
// stay strictly invariant over time while linear displacement grows with distance from Helios.
const before = at(orbiters()[0]);
const outerOrbiter = orbiters()[orbiters().length - 1];
const orb1Rest = starWorld(orbiters()[0], 0);
const orb2Rest = starWorld(outerOrbiter, 0);
const restDeltaAngle = Math.atan2(orb2Rest.z, orb2Rest.x) - Math.atan2(orb1Rest.z, orb1Rest.x);
const camBeforeDrag = sky.cameraState();
const target = element({}, {});
field.dispatch("pointerdown", { button: 0, clientX: 900, clientY: 300, pointerId: 1, target });
field.dispatch("pointermove", { clientX: 600, clientY: 360, target });
field.dispatch("pointerup", {});
for (let i = 0; i < 60; i += 1) frame(45);
const camAfterDrag = sky.cameraState();
if (
  Math.hypot(
    camAfterDrag.position.x - camBeforeDrag.position.x,
    camAfterDrag.position.y - camBeforeDrag.position.y,
    camAfterDrag.position.z - camBeforeDrag.position.z,
  ) > 1e-4
) {
  fail("purist UX: manual pointer drag must not rotate the camera");
}
const after = at(orbiters()[0]);
if (Math.hypot(after.x - before.x, after.y - before.y) < 1) fail("the clock turned, the sigil did not");
const orb1After = starWorld(orbiters()[0], 45);
const orb2After = starWorld(outerOrbiter, 45);
const afterDeltaAngle = Math.atan2(orb2After.z, orb2After.x) - Math.atan2(orb1After.z, orb1After.x);
const angleDrift = Math.atan2(Math.sin(afterDeltaAngle - restDeltaAngle), Math.cos(afterDeltaAngle - restDeltaAngle));
if (Math.abs(angleDrift) > 1e-6) {
  fail(`synchronous rotation: relative angle between orbiters drifted by ${angleDrift} rad`);
}
const distMoved1 = Math.hypot(orb1After.x - orb1Rest.x, orb1After.z - orb1Rest.z);
const distMoved2 = Math.hypot(orb2After.x - orb2Rest.x, orb2After.z - orb2Rest.z);
if (!(distMoved1 < distMoved2)) {
  fail(`synchronous rotation: inner orbiter moved ${distMoved1} >= outer orbiter ${distMoved2}`);
}
sigilsRideTheirRings(45, "orbiting");
halosFollowTheirSigils(45, "orbiting");

// Intimate view: camera flies to track agent-1 in 3D space with a continuous single-shot traveling
// (smooth ease-in acceleration, interpolated uViewShift.y, progressive scale & cosmic backdrop fade,
// and bounded frontal approach angle), then glides to agent-2.
const preFlightDist = sky.cameraState().distance;
const body1 = findBodyGroups().get("agent-1");
const body0 = findBodyGroups().get("agent-0");
if (!body1 || !body0) fail("intimate: agent-1 or agent-0 3D body missing");
const preFlightScale1 = body1.scale.x;
let skyMeshPre = null;
let discMeshPre = null;
drawn.traverse((object) => {
  if (object.userData?.isSkyBackdrop) skyMeshPre = object;
  if (object.userData?.isDustDisc) discMeshPre = object;
});
currentView = "intimate";
currentViewId = "agent-1";
frame(10);
const distAfter1 = sky.cameraState().distance;
const step1Dist = Math.abs(distAfter1 - preFlightDist);
const shiftAfter1 = Math.abs(skyMeshPre.material.uniforms.uViewShift.value.y);
if (shiftAfter1 > 0.12) {
  fail(`cinematic traveling: uViewShift.y snapped on frame 1 (${shiftAfter1}) instead of interpolating smoothly`);
}
if (!body0.visible || discMeshPre.material.uniforms.uFade.value < 0.5) {
  fail(
    `cinematic traveling: non-focused bodies and dust disc must fade progressively during flight instead of cutting on frame 1 (body0.visible=${body0.visible}, discFade=${discMeshPre.material.uniforms.uFade.value})`,
  );
}
if (Math.abs(body1.scale.x - preFlightScale1) > 0.08) {
  fail(`cinematic traveling: focused planet scale snapped on frame 1 (${preFlightScale1} -> ${body1.scale.x})`);
}
for (let i = 0; i < 6; i += 1) frame(10);
const distAfter7 = sky.cameraState().distance;
frame(10);
const distAfter8 = sky.cameraState().distance;
const step8Dist = Math.abs(distAfter8 - distAfter7);
if (!(step8Dist > step1Dist * 1.15)) {
  fail(
    `cinematic traveling: camera dolly must ease-in smoothly from rest (frame 1 step=${step1Dist} vs frame 8 step=${step8Dist})`,
  );
}
for (let i = 0; i < 82; i += 1) frame(10);
const camState1 = sky.cameraState ? sky.cameraState() : null;
if (!camState1) fail("sky must expose cameraState() for 3D choreography verification");
const distTo1 = Math.hypot(
  camState1.target.x - body1.position.x,
  camState1.target.y - body1.position.y,
  camState1.target.z - body1.position.z,
);
if (distTo1 > 0.25) {
  fail(`intimate: camera target ${JSON.stringify(camState1.target)} did not lock onto agent-1 at ${JSON.stringify(body1.position)}`);
}
const dxCam1 = camState1.position.x - camState1.target.x;
const dzCam1 = camState1.position.z - camState1.target.z;
const settledAz1 = Math.atan2(dxCam1, dzCam1);
if (Math.abs(settledAz1) > 0.30) {
  fail(`cinematic traveling: intimate approach azimuth must stay frontal and bounded (|az| <= 0.30 rad, got ${settledAz1})`);
}

currentViewId = "agent-2";
frame(15);
if (!body1.visible) {
  fail("cinematic traveling: previous agent body1 must cross-fade smoothly on conversation switch instead of vanishing on frame 1");
}
for (let i = 0; i < 89; i += 1) frame(15);
const body2 = findBodyGroups().get("agent-2");
const camState2 = sky.cameraState();
const distTo2 = Math.hypot(
  camState2.target.x - body2.position.x,
  camState2.target.y - body2.position.y,
  camState2.target.z - body2.position.z,
);
if (distTo2 > 0.25) {
  fail(`intimate switch: camera target did not fly from agent-1 to agent-2 (dist=${distTo2})`);
}
if (!body2.visible || body1.visible) {
  fail("intimate: only the focused agent's 3D body may be visible in intimate view");
}
// Intimate 1:1 zenith lock: working, awaiting_approval, dreaming, queued, and error must NEVER translate the planet or its label vertically.
placeOrbits(15, sky);
const intimateIdleY = parseFloat(stars[2].style.getPropertyValue("--y"));
const intimateIdlePosY = body2.position.y;
for (const st of ["thinking", "tool", "speaking", "awaiting_approval", "dreaming", "queued", "error"]) {
  sky.setPresence("agent-2", st);
  for (let i = 0; i < 30; i += 1) frame(15);
  const stY = parseFloat(stars[2].style.getPropertyValue("--y"));
  if (Math.abs(body2.position.y - intimateIdlePosY) > 1e-4 || Math.abs(stY - intimateIdleY) > 0.05) {
    fail(
      `intimate zenith lock: agent-2 translated vertically in state '${st}' (posY=${body2.position.y} vs ${intimateIdlePosY}, --y=${stY} vs ${intimateIdleY})`,
    );
  }
}
sky.setPresence("agent-2", "idle");
for (let i = 0; i < 95; i += 1) frame(15);

// Circle view: members (agent-1, agent-2, agent-3) gather into a 3D panoramic council arc (y > 0.5)
// while non-members stay on the orbital plane, and camera stays steady when council members speak.
currentView = "circle";
currentViewId = "c1";
for (let i = 0; i < 100; i += 1) frame(20);
const circleBodies = findBodyGroups();
const refY = circleBodies.get("agent-1")?.position.y;
const refZ = circleBodies.get("agent-1")?.position.z;
for (const memberId of ["agent-1", "agent-2", "agent-3"]) {
  const memberGroup = circleBodies.get(memberId);
  if (!memberGroup || memberGroup.position.y < 0.5) {
    fail(`circle: member ${memberId} did not rise into 3D council conjunction (y=${memberGroup?.position.y})`);
  }
  if (Math.abs(memberGroup.position.y - refY) > 1e-4 || Math.abs(memberGroup.position.z - refZ) > 1e-4) {
    fail(`circle: member ${memberId} is not vertically aligned with peers (y=${memberGroup.position.y} vs ${refY}, z=${memberGroup.position.z} vs ${refZ})`);
  }
  let memberUniforms = null;
  memberGroup.traverse((child) => {
    if (child.material?.uniforms?.uBodyType !== undefined && child !== memberGroup.children[0]) {
      if (!memberUniforms) memberUniforms = child.material.uniforms;
    }
  });
  if (memberUniforms) {
    const viewDir = memberUniforms.uViewDir.value;
    const sunDir = memberUniforms.uSunDir.value;
    const frontDot = -(viewDir.x * sunDir.x + viewDir.y * sunDir.y + viewDir.z * sunDir.z);
    if (frontDot < 0.75) {
      fail(`circle: member ${memberId} should receive 3/4 front key lighting in conversation header (frontDot=${frontDot})`);
    }
    const sc = memberUniforms.uSunColour.value;
    if (!Number.isFinite(sc.r) || !Number.isFinite(sc.g) || !Number.isFinite(sc.b) || sc.r < 0.2) {
      fail(`circle: member ${memberId} has invalid uSunColour (${sc.r}, ${sc.g}, ${sc.b})`);
    }
  }
}
const m1X = circleBodies.get("agent-1").position.x;
const m3X = circleBodies.get("agent-3").position.x;
if (Math.abs(m3X - m1X) < 1.0) {
  fail(`circle: council members should spread across a panoramic 3D arc (m1.x=${m1X}, m3.x=${m3X})`);
}
const steadyCircleCam = sky.cameraState();
if (sky.setPresence) sky.setPresence("agent-1", "speaking");
if (typeof sky.isActive !== "function" || !sky.isActive()) {
  fail("circle: sky.isActive() must return true while activeMix is transitioning into speaking stance");
}
for (let i = 0; i < 45; i += 1) frame(20);
const afterSpeakCam = sky.cameraState();
const camJerk = Math.hypot(
  afterSpeakCam.target.x - steadyCircleCam.target.x,
  afterSpeakCam.target.y - steadyCircleCam.target.y,
  afterSpeakCam.target.z - steadyCircleCam.target.z,
);
if (camJerk > 1e-4) {
  fail(`circle: camera jerked when agent-1 started speaking (delta=${camJerk})`);
}
const activeSpeakGroup = circleBodies.get("agent-1");
const idlePeerGroup = circleBodies.get("agent-2");
const activeStarY = parseFloat(stars[1].style.getPropertyValue("--y"));
const idleStarY = parseFloat(stars[2].style.getPropertyValue("--y"));
const camDistOf = (grp) =>
  Math.hypot(
    afterSpeakCam.position.x - grp.position.x,
    afterSpeakCam.position.y - grp.position.y,
    afterSpeakCam.position.z - grp.position.z,
  );
if (Math.abs(activeStarY - idleStarY) > 0.35) {
  fail(
    `circle: active agent-1 must stay horizontally aligned with council horizon without sagging down (--y=${activeStarY} vs ${idleStarY})`,
  );
}
if (!(camDistOf(activeSpeakGroup) < camDistOf(idlePeerGroup) - 0.35)) {
  fail(
    `circle: active agent-1 must advance along camera sightline in Z depth (dist=${camDistOf(activeSpeakGroup)} vs peer=${camDistOf(idlePeerGroup)})`,
  );
}
let agent1Impostor = null;
let agent2Impostor = null;
activeSpeakGroup.traverse((child) => {
  if (child.material?.uniforms?.uBodyType !== undefined && child !== activeSpeakGroup.children[0]) {
    if (!agent1Impostor) agent1Impostor = child;
  }
});
idlePeerGroup.traverse((child) => {
  if (child.material?.uniforms?.uBodyType !== undefined && child !== idlePeerGroup.children[0]) {
    if (!agent2Impostor) agent2Impostor = child;
  }
});
if (!agent1Impostor?.material?.uniforms?.uStateMix || !agent2Impostor?.material?.uniforms?.uAuxMix) {
  fail("circle: celestial body impostors must expose uStateMix and uAuxMix vec4 uniforms");
}
if (!(agent2Impostor.material.uniforms.uAuxMix.value.w > 0.35)) {
  fail(
    `circle: idle peer agent-2 should receive subtle council penumbra (peerDim > 0.35) while agent-1 speaks, got ${agent2Impostor.material.uniforms.uAuxMix.value.w}`,
  );
}
if ("pulseWhisper" in sky) {
  fail("orrery: dead pulseWhisper no-op method must be removed from orreryView");
}
for (let i = 0; i < 95; i += 1) frame(20);
if (sky.isActive()) {
  fail("circle: sky.isActive() must return false once steady-state active envelope has settled");
}

// Unified active state contract (`thinking` / `tool` / `speaking` must produce the exact same
// visual uniform state with zero single-frame tool flash or speaking delta spikes) + idle pulseBody.
const steadyByActivePhase = {};
for (const activePhase of ["thinking", "tool", "speaking"]) {
  sky.setPresence("agent-1", activePhase);
  for (let i = 0; i < 45; i += 1) frame(20);
  const st = agent1Impostor.material.uniforms.uStateMix.value;
  steadyByActivePhase[activePhase] = { x: st.x, y: st.y, z: st.z, w: st.w };
  if (!(st.x > 0.95 && st.y === 0 && st.z === 0 && st.w === 0)) {
    fail(
      `unified active: '${activePhase}' must converge to activeMix>0.95 with y=0,z=0,w=0, got (${st.x}, ${st.y}, ${st.z}, ${st.w})`,
    );
  }
}
for (const [a, b] of [
  ["thinking", "tool"],
  ["tool", "speaking"],
]) {
  const sa = steadyByActivePhase[a];
  const sb = steadyByActivePhase[b];
  if (Math.abs(sa.x - sb.x) > 1e-4 || sa.y !== sb.y || sa.z !== sb.z) {
    fail(
      `unified active: '${a}' and '${b}' must render identically (${JSON.stringify(sa)} vs ${JSON.stringify(sb)})`,
    );
  }
}

sky.setPresence("agent-1", "thinking");
for (let i = 0; i < 40; i += 1) frame(20);
const carrierBeforeTool = agent1Impostor.material.uniforms.uStateMix.value.x;
if (!(carrierBeforeTool > 0.85)) {
  fail(`anti-strobe: expected carrier activeMix > 0.85 in thinking, got ${carrierBeforeTool}`);
}
sky.setPresence("agent-1", "tool");
frame(20); // 16ms tool phase transition must cause zero flash or dip
const atToolFrame = agent1Impostor.material.uniforms.uStateMix.value;
if (
  atToolFrame.y !== 0 ||
  atToolFrame.z !== 0 ||
  Math.abs(atToolFrame.x - carrierBeforeTool) >= 0.01
) {
  fail(
    `unified active: 16ms tool transition must not flash or jump (before=${carrierBeforeTool}, atTool=(${atToolFrame.x}, ${atToolFrame.y}, ${atToolFrame.z}))`,
  );
}
sky.setPresence("agent-1", "speaking");
let minCarrierDuringChain = 1.0;
for (let i = 0; i < 15; i += 1) {
  frame(20);
  const v = agent1Impostor.material.uniforms.uStateMix.value;
  if (v.y !== 0 || v.z !== 0) {
    fail(`unified active: tool/speak channels must stay zero during speaking, got y=${v.y}, z=${v.z}`);
  }
  minCarrierDuringChain = Math.min(minCarrierDuringChain, v.x);
}
if (!(minCarrierDuringChain > 0.85)) {
  fail(`anti-strobe: carrier activeMix dipped during thinking->tool->speaking chain (min=${minCarrierDuringChain})`);
}

sky.setPresence("agent-1", "idle");
for (let i = 0; i < 95; i += 1) frame(20);
sky.pulseBody("agent-1", 1.0);
for (let i = 0; i < 6; i += 1) frame(20);
const idlePulseZ = agent1Impostor.material.uniforms.uStateMix.value.z;
if (!(idlePulseZ > 0.2)) {
  fail(`idle pulseBody: sky.pulseBody() while idle must smoothly drive uStateMix.z > 0.2, got ${idlePulseZ}`);
}
for (let i = 0; i < 95; i += 1) frame(20);
if (sky.isActive()) {
  fail("idle pulseBody: sky.isActive() must settle back to false once pulseBody decays");
}

// awaiting_approval: Annular Eclipse & Amber Diamond Ring + relativistic time-dilation stasis (~0.08x spin & moons).
sky.setPresence("agent-1", "awaiting_approval");
for (let i = 0; i < 65; i += 1) frame(20);
const holdVal = agent1Impostor.material.uniforms.uStateMix.value.w;
if (!(holdVal > 0.9)) {
  fail(`awaiting_approval: expected holdMix (uStateMix.w) > 0.9, got ${holdVal}`);
}
const spinHold0 = agent1Impostor.material.uniforms.uSpinPhase.value;
for (let i = 0; i < 20; i += 1) frame(20);
const spinHoldDelta = agent1Impostor.material.uniforms.uSpinPhase.value - spinHold0;
if (!(spinHoldDelta > 0 && spinHoldDelta < 0.065)) {
  fail(`awaiting_approval: expected relativistic time-dilation stasis on uSpinPhase (0 < delta < 0.065 over 320ms), got ${spinHoldDelta}`);
}

// Secondary states: queued (uAuxMix.x) and error (uAuxMix.z).
sky.setPresence("agent-1", "queued");
for (let i = 0; i < 45; i += 1) frame(20);
if (!(agent1Impostor.material.uniforms.uAuxMix.value.x > 0.85)) {
  fail(`queued: expected queuedMix (uAuxMix.x) > 0.85, got ${agent1Impostor.material.uniforms.uAuxMix.value.x}`);
}
sky.setPresence("agent-1", "error");
for (let i = 0; i < 45; i += 1) frame(20);
if (!(agent1Impostor.material.uniforms.uAuxMix.value.z > 0.85)) {
  fail(`error: expected errorMix (uAuxMix.z) > 0.85, got ${agent1Impostor.material.uniforms.uAuxMix.value.z}`);
}

sky.setPresence("agent-1", "idle");
if (!sky.isActive()) {
  fail("circle: sky.isActive() must return true while state envelopes transition back to idle");
}
for (let i = 0; i < 120; i += 1) frame(20);
if (sky.isActive()) {
  fail("circle: sky.isActive() must settle back to false after returning to idle");
}

// Dreaming must have zero displacement, subtle dimming, and nocturnal bioluminescence (uAuxMix.y).
sky.setPresence("agent-1", "dreaming");
for (let i = 0; i < 50; i += 1) frame(20);
if (
  Math.abs(activeSpeakGroup.position.y - idlePeerGroup.position.y) > 1e-4 ||
  Math.abs(activeSpeakGroup.position.z - idlePeerGroup.position.z) > 1e-4
) {
  fail(
    `dreaming: agent-1 must not move when dreaming (y=${activeSpeakGroup.position.y} vs ${idlePeerGroup.position.y}, z=${activeSpeakGroup.position.z} vs ${idlePeerGroup.position.z})`,
  );
}
if (
  !agent1Impostor ||
  !(agent1Impostor.material.uniforms.uEclipse.value < 0.92) ||
  !(agent1Impostor.material.uniforms.uAuxMix.value.y > 0.85)
) {
  fail(
    `dreaming: expected subtle dimming (uEclipse < 0.92) and dreamMix > 0.85, got eclipse=${agent1Impostor?.material.uniforms.uEclipse.value}, dreamMix=${agent1Impostor?.material.uniforms.uAuxMix.value.y}`,
  );
}
sky.setPresence("agent-1", "idle");
for (let i = 0; i < 95; i += 1) frame(20);

// Verify pure raymarched astrophysics: no extra meshes, no 2D 8-dash yellow ring, and all raymarched state phenomena present.
let extraEffectFound = false;
drawn.traverse((object) => {
  if (object.userData?.isToolProbe || object.userData?.isDreamMotes) {
    extraEffectFound = true;
  }
  if (object.material && typeof object.material.fragmentShader === "string") {
    if (
      object.material.fragmentShader.includes("cos(holdAng * 8.0)") ||
      object.material.fragmentShader.includes("smoothstep(0.56, 0.64, r)") ||
      object.material.fragmentShader.includes("thinkWave") ||
      object.material.fragmentShader.includes("scanBand") ||
      object.material.fragmentShader.includes("speakCurtain") ||
      object.material.fragmentShader.includes("nightVeins")
    ) {
      extraEffectFound = true;
    }
  }
});
if (extraEffectFound) {
  fail("scene: legacy 2D dashed yellow hold ring (cos(holdAng * 8.0)) and extra effect meshes must be removed");
}
for (const requiredToken of [
  "uStateMix",
  "airglowMix",
  "evalDiamondEclipse",
  "evalVocalAirglow",
  "evalNoctilucentDream",
  "evalGeomagneticStorm",
]) {
  if (!agent1Impostor.material.fragmentShader.includes(requiredToken)) {
    fail(`shader: BODY_FRAGMENT missing astrophysical state raymarching token '${requiredToken}'`);
  }
}
for (const forbiddenToken of [
  "evalPolarAurora",
  "evalSubCloudStorm",
  "polarMagnetoHood",
  "auroraCurtain",
  "spokeWave",
  "sin(hExo * 26.0 - time * 4.2)",
  "max(0.0, dPerp - 0.985)",
  "mix(1.0, 0.52, sphereAlpha)",
]) {
  if (agent1Impostor.material.fragmentShader.includes(forbiddenToken)) {
    fail(`shader: BODY_FRAGMENT must not include removed polar aurora, storm, or radar-halo artifact '${forbiddenToken}'`);
  }
}

const sunGroup = circleBodies.get("agent-0");
if (!sunGroup || Math.abs(sunGroup.position.y) > 0.05) {
  fail(`circle: non-member agent-0 should remain on orbital plane, got y=${sunGroup?.position.y}`);
}
if (sunGroup.visible) {
  fail("circle: non-member planet must be hidden in circle view instead of shown faded in the background");
}
let filamentFound = false;
let starRaymarchedFound = false;
let planetRaymarchedFound = false;
let animatedShaderTime = false;
let dynamicSunDirFound = false;
drawn.traverse((object) => {
  if (object.isLine || object.userData?.whisperId || object.userData?.circleId) {
    filamentFound = true;
  }
  if (object.material && typeof object.material.fragmentShader === "string") {
    const frag = object.material.fragmentShader;
    if (frag.includes("voronoi3D") && frag.includes("evalBlackbody")) {
      starRaymarchedFound = true;
    }
    if (frag.includes("computeAtmosphere") && frag.includes("orenNayar") && frag.includes("phaseMie")) {
      planetRaymarchedFound = true;
    }
    if (object.material.uniforms?.uBodyType !== undefined) {
      if (object.material.uniforms?.uTime?.value > 0) animatedShaderTime = true;
      if (object.material.uniforms?.uSunDir?.value) dynamicSunDirFound = true;
    }
  }
});
if (filamentFound) fail("scene: 3D filaments/conduits between agents must not be rendered");
if (!starRaymarchedFound || !planetRaymarchedFound) {
  fail("scene: specialized raymarched fragment shaders (star voronoi3D+evalBlackbody & planet computeAtmosphere+orenNayar+phaseMie) not found");
}
if (!animatedShaderTime) fail("scene: uTime uniform did not advance at rest");
if (!dynamicSunDirFound) fail("scene: dynamic uSunDir uniform not wired on celestial bodies");

// Helios (agent-0, uBodyType == 0) must respect the agent's configured hue instead of hardcoded solar orange.
let sunImpostor = null;
sunGroup.traverse((child) => {
  if (child.material?.uniforms?.uBodyType?.value === 0 && child !== sunGroup.children[0]) {
    if (!sunImpostor) sunImpostor = child;
  }
});
if (!sunImpostor) fail("sun: impostor mesh with uBodyType == 0 not found on agent-0");
if (!sunImpostor.material.uniforms.uSpinPhase) {
  fail("shader: celestial bodies must expose continuous uSpinPhase uniform");
}
// Switching state must integrate uSpinPhase smoothly without a discontinuous jump.
const phaseBeforeThink = sunImpostor.material.uniforms.uSpinPhase.value;
sky.setPresence("agent-0", "thinking");
frame(20.5);
const phaseAfterOneFrame = sunImpostor.material.uniforms.uSpinPhase.value;
if (Math.abs(phaseAfterOneFrame - phaseBeforeThink) > 0.15) {
  fail(`shader: uSpinPhase jumped discontinuously on state change (${phaseBeforeThink} -> ${phaseAfterOneFrame})`);
}
sky.setPresence("agent-0", "idle");

// Majestic self-rotation contract:
// - Planets rotate in ~80s..143s per revolution (omega = 0.044 + uEnergy * 0.034 rad/s, ~103s at uEnergy=0.5).
// - Helios photosphere rotates in ~85s..136s per revolution (0.046 + uEnergy * 0.028 rad/s) and corona at 0.044 rad/s,
//   with ~2x gentler convective granulation (voronoi3D at uTime * 0.52).
// - Zonal jets (0.032), telluric clouds (0.0085 + 0.0055 * uEnergy), and Keplerian rings (uTime * 0.19) are harmonized,
//   and 3D moons orbit at baseOmega = 0.088 + energy * 0.032 (~60s per inner lunar orbit).
const planet1HitSphere = circleBodies.get("agent-1")?.children?.[0];
const planet1SpinPhase = agent1Impostor.material.uniforms.uSpinPhase.value;
const planet1EffectiveOmega = planet1HitSphere ? planet1HitSphere.rotation.y / Math.max(planet1SpinPhase, 1e-6) : 0;
if (!(planet1EffectiveOmega >= 0.043 && planet1EffectiveOmega <= 0.079)) {
  fail(
    `rotation: planetary axial angular speed must stay in majestic [0.044, 0.078] rad/s (~80s..143s/turn), got ${planet1EffectiveOmega}`,
  );
}
const sunFrag = sunImpostor.material.fragmentShader;
const ringedFrag = bodyFragmentForType(1);
const gasFrag = bodyFragmentForType(2);
const rockyFrag = bodyFragmentForType(3);
const moonFrag = bodyFragmentForType(4);
if (
  !ringedFrag.includes("spinPhase * (0.044 + uEnergy * 0.034)") ||
  !gasFrag.includes("spinPhase * (0.044 + uEnergy * 0.034)") ||
  !rockyFrag.includes("spinPhase * (0.044 + uEnergy * 0.034)") ||
  !sunFrag.includes("spinPhase * (0.046 + uEnergy * 0.028)") ||
  !sunFrag.includes("spinPhase * 0.044") ||
  !sunFrag.includes("uTime * 0.52") ||
  !gasFrag.includes("sin(q.y * bandFreq * 3.14159265) * 0.032") ||
  !rockyFrag.includes("uTime * (0.0085 + 0.0055 * uEnergy)") ||
  !ringedFrag.includes("uTime * 0.19 / pow(max(rr, 1.0), 1.5)") ||
  !js62.includes("0.088 + (energy ?? 0.5) * 0.032")
) {
  fail(
    "rotation: specialized body shaders and populateMoons must use the slowed majestic axial, solar, cloud, ring, and lunar angular velocities",
  );
}
if (
  !sunFrag.includes("promArch") ||
  !ringedFrag.includes("daySide") ||
  !ringedFrag.includes("atmosphereColor") ||
  !rockyFrag.includes("continentBase") ||
  !rockyFrag.includes("craterRim") ||
  !rockyFrag.includes("polarIce") ||
  !rockyFrag.includes("cloudShadow") ||
  !rockyFrag.includes("lavaGlow") ||
  !gasFrag.includes("greatSpot") ||
  !gasFrag.includes("polarVortex") ||
  !gasFrag.includes("nPertGas") ||
  !gasFrag.includes("troposphericGlow")
) {
  fail("shader: specialized body shaders missing required astrophysical surface/atmosphere tokens");
}
if (
  sunFrag.includes("greatSpot") ||
  sunFrag.includes("continentBase") ||
  sunFrag.includes("rgssOffset") ||
  gasFrag.includes("promArch") ||
  gasFrag.includes("continentBase") ||
  gasFrag.includes("rgssOffset") ||
  rockyFrag.includes("promArch") ||
  rockyFrag.includes("greatSpot") ||
  rockyFrag.includes("rgssOffset") ||
  ringedFrag.includes("promArch") ||
  ringedFrag.includes("greatSpot") ||
  ringedFrag.includes("continentBase") ||
  moonFrag.includes("computeAtmosphere") ||
  moonFrag.includes("evalDiamondEclipse") ||
  moonFrag.includes("greatSpot") ||
  moonFrag.includes("continentBase") ||
  moonFrag.includes("promArch")
) {
  fail("shader: specialized body shaders must not contain dead cross-archetype GLSL branches");
}
if (sunImpostor.material.uniforms.uWarmth === undefined) {
  fail("shader: celestial bodies must expose uWarmth uniform for real-time telluric climate modulation");
}

sky.previewGenesis({ seed: "agent-0", hue: 210, warmth: 0.75, energy: 0.6, rigor: 0.5 });
frame(21);
const sunCol = sunImpostor.material.uniforms.uColour.value;
const sunDeep = sunImpostor.material.uniforms.uDeep.value;
const sunLightCol = sunImpostor.material.uniforms.uSunColour.value;
if (!(sunCol.b > sunCol.r * 2.2 && sunCol.g > sunCol.r && sunDeep.b > sunDeep.r * 5.0)) {
  fail(`sun: expected blue uColour/uDeep for hue=210, got uColour=(${sunCol.r},${sunCol.g},${sunCol.b})`);
}
if (!(sunLightCol.b > sunLightCol.r * 1.9 && sunLightCol.g > sunLightCol.r)) {
  fail(`sun: expected uSunColour to follow sun hue=210, got r=${sunLightCol.r}, g=${sunLightCol.g}, b=${sunLightCol.b}`);
}
// Empty seed (from "New agent" create form) must not overwrite Helios's colour.
sky.previewGenesis({ seed: "", hue: 10, warmth: 0.9, energy: 0.5, rigor: 0.5 });
const sunColAfterEmpty = sunImpostor.material.uniforms.uColour.value;
if (!(sunColAfterEmpty.b > sunColAfterEmpty.r * 2.2)) {
  fail("sun: previewGenesis with empty seed overwrote Helios colour");
}

// No snowglobe particle cloud (`dust` Points without `aLit`) may clutter the void;
// instead, a procedural 3D sky backdrop mesh (`isSkyBackdrop`) renders the Milky Way,
// absorption dust lanes, 3D hash starfield, and Helios's hopeful beacon with camera parallax.
let snowglobePoints = 0;
let skyBackdrop = null;
let dustDisc = null;
let asteroidBelt = null;
let debrisBelt = null;
drawn.traverse((object) => {
  if (
    object.isPoints &&
    !object.geometry.getAttribute("aLit") &&
    !object.userData?.isDebrisBelt
  ) {
    snowglobePoints += 1;
  }
  if (object.userData?.isSkyBackdrop) skyBackdrop = object;
  if (object.userData?.isDustDisc) dustDisc = object;
  if (object.userData?.isAsteroidBelt) asteroidBelt = object;
  if (object.userData?.isDebrisBelt) debrisBelt = object;
});
if (snowglobePoints > 0) {
  fail(`sky: expected 0 snowglobe dust particle clouds, found ${snowglobePoints}`);
}
if (!skyBackdrop || !skyBackdrop.material?.fragmentShader) {
  fail("sky: procedural 3D sky backdrop mesh (isSkyBackdrop) not found in scene");
}
if (!dustDisc || !dustDisc.material?.fragmentShader) {
  fail("orrery: unified protoplanetary dust disc mesh (isDustDisc) not found in scene");
}
const discFrag = dustDisc.material.fragmentShader;
for (const token of [
  "uPlanets",
  "uClock",
  "planetWake",
  "shadowCone",
  "orbitLine",
  "zFade",
  "inTorusZone",
  "discFbm4",
  "rotMacro",
  "rotMed",
  "rotFine",
  "qVein",
]) {
  if (!discFrag.includes(token)) {
    fail(`orrery: DISC_FRAGMENT missing expected procedural token '${token}'`);
  }
}
for (const forbiddenToken of ["wispGasA", "wispGasB", "innerWisp", "lobe1", "lobe2", "trailGroove", "ringGap"]) {
  if (discFrag.includes(forbiddenToken)) {
    fail(`orrery: DISC_FRAGMENT must not include forbidden token '${forbiddenToken}' (no inner wisps or concentric orbital trenches)`);
  }
}
if (!asteroidBelt || !asteroidBelt.isInstancedMesh || !asteroidBelt.geometry.getAttribute("aOrbit")) {
  fail("orrery: low-poly asteroid InstancedMesh (isAsteroidBelt) with aOrbit attribute not found");
}
if (!debrisBelt || !debrisBelt.isPoints || !debrisBelt.geometry.getAttribute("aOrbit")) {
  fail("orrery: fine debris Points (isDebrisBelt) with aOrbit attribute not found");
}
if (
  !asteroidBelt.material.vertexShader.includes("uClock") ||
  !asteroidBelt.material.vertexShader.includes("float omega = uBaseOmega * kepFactor * seedDrift;") ||
  !asteroidBelt.material.vertexShader.includes("vWakeVis") ||
  !asteroidBelt.material.vertexShader.includes("subpxRatio") ||
  !asteroidBelt.material.fragmentShader.includes("uPlanets") ||
  asteroidBelt.material.fragmentShader.includes("dFdx(") ||
  !debrisBelt.material.vertexShader.includes("float omega = uBaseOmega * kepFactor * seedDrift;") ||
  !debrisBelt.material.vertexShader.includes("vWakeVis") ||
  !debrisBelt.material.vertexShader.includes("subpxEnergy") ||
  Math.abs(asteroidBelt.material.uniforms.uBaseOmega.value - (Math.PI * 2) / 600) > 1e-6 ||
  Math.abs(debrisBelt.material.uniforms.uBaseOmega.value - (Math.PI * 2) / 600) > 1e-6
) {
  fail("orrery: asteroid/debris shaders must animate differential orbital drift (omega = uBaseOmega * kepFactor * seedDrift) via uClock, precompute vWakeVis in vertex shader, and avoid sub-pixel dFdx/point-snapping scintillation");
}
if (
  !asteroidBelt.material.vertexShader.includes("axis2") ||
  !asteroidBelt.material.vertexShader.includes("spin2") ||
  !asteroidBelt.material.vertexShader.includes("sizeNorm") ||
  !asteroidBelt.material.vertexShader.includes("vLocalAlbedo") ||
  !asteroidBelt.material.fragmentShader.includes("vLocalAlbedo") ||
  debrisBelt.material.vertexShader.includes("uTime")
) {
  fail(
    "orrery: asteroidBelt must animate 3D dual-axis tumbling (axis1 + axis2, spin1 + spin2) scaled inversely by rock size (sizeNorm) with rotating object-space mineral contrast (vLocalAlbedo), while debrisBelt remains calm without uTime scintillation",
  );
}
{
  const posArr = asteroidBelt.geometry.getAttribute("position").array;
  let minR = Infinity;
  let maxR = 0;
  for (let i = 0; i < posArr.length; i += 3) {
    const rad = Math.hypot(posArr[i], posArr[i + 1], posArr[i + 2]);
    if (rad < minR) minR = rad;
    if (rad > maxR) maxR = rad;
  }
  const spread = maxR - minR;
  if (!(spread >= 0.18 && spread <= 0.35)) {
    fail(
      `orrery: sharedRockGeo must have compact faceted boulder relief (0.18 <= maxR - minR <= 0.35) without cigar elongation, got ${spread}`,
    );
  }
  const orbitArr = asteroidBelt.geometry.getAttribute("aOrbit").array;
  let maxRockScale = 0;
  for (let i = 3; i < orbitArr.length; i += 4) {
    if (orbitArr[i] > maxRockScale) maxRockScale = orbitArr[i];
  }
  if (!(maxRockScale > 0.015 && maxRockScale <= 0.026)) {
    fail(
      `orrery: asteroid rockScale must stay smaller than planetary moons (0.015 < maxRockScale <= 0.026), got ${maxRockScale}`,
    );
  }
  if (asteroidBelt.material.vertexShader.includes("1.18 + 0.52")) {
    fail("orrery: ASTEROID_VERTEX must use compact triaxial proportions, not elongated cigar anisotropy (1.18 + 0.52)");
  }
}
if (dustDisc.material.uniforms.uFade.value > 0.01 || asteroidBelt.material.uniforms.uFade.value > 0.01) {
  fail("orrery: dust disc and asteroid belt must fade out (uFade == 0) in circle conversation view");
}
const skyFrag = skyBackdrop.material.fragmentShader;
for (const token of ["galNormal", "dustLanes", "starLayer", "uSunPos", "uSunColour"]) {
  if (!skyFrag.includes(token)) {
    fail(`sky: SKY_FRAGMENT missing expected procedural token '${token}'`);
  }
}
const circleSkyFade = skyBackdrop.material.uniforms.uFade.value;
const circleForward = skyBackdrop.material.uniforms.uCamForward.value.clone();

// Return to field view and verify round trip with replaced DOM star elements.
currentView = "field";
currentViewId = "";
stars = stars.map((star, i) => {
  if (i === 1) return star;
  star.isConnected = false;
  return element({ ...star.attrs }, Object.fromEntries(star.declared));
});
for (let i = 0; i < 5; i += 1) frame(30);
const midReturnWorld1 = sky.agentWorld("agent-1");
if (!midReturnWorld1 || !(midReturnWorld1.y > 0.2)) {
  fail(`circle return: expected agent-1 to still be descending in 3D space at frame 5, got y=${midReturnWorld1?.y}`);
}
const midReturnSeen1 = sky.project(midReturnWorld1, midReturnWorld1.diameter);
const midReturnStar1 = at(stars[1]);
if (Math.abs(midReturnSeen1.y - midReturnStar1.y) > 0.5) {
  fail(
    `circle return: HTML star label detached from descending 3D body at frame 5 (star.y=${midReturnStar1.y}, 3D projected y=${midReturnSeen1.y})`,
  );
}
for (let i = 0; i < 115; i += 1) frame(30);
const fieldSkyFade = skyBackdrop.material.uniforms.uFade.value;
const fieldForward = skyBackdrop.material.uniforms.uCamForward.value.clone();
if (!(fieldSkyFade > circleSkyFade * 1.5)) {
  fail(`sky: expected field uFade (${fieldSkyFade}) > conversation uFade (${circleSkyFade})`);
}
if (!(dustDisc.material.uniforms.uFade.value > 0.8 && asteroidBelt.material.uniforms.uFade.value > 0.8)) {
  fail(`orrery: dust disc and asteroid belt must be visible in field view (got disc=${dustDisc.material.uniforms.uFade.value}, asteroids=${asteroidBelt.material.uniforms.uFade.value})`);
}
if (!(dustDisc.material.uniforms.uPlanetCount.value >= 1)) {
  fail(`orrery: dust disc uPlanetCount must reflect active orbiters (got ${dustDisc.material.uniforms.uPlanetCount.value})`);
}
if (fieldForward.distanceTo(circleForward) < 0.05) {
  fail("sky: uCamForward did not rotate with camera between circle and field views");
}
for (let i = 0; i < 60; i += 1) frame(32);
const restForwardA = skyBackdrop.material.uniforms.uCamForward.value.clone();
for (let i = 0; i < 90; i += 1) frame(35 + i * 0.2);
const restForwardB = skyBackdrop.material.uniforms.uCamForward.value.clone();
if (restForwardA.distanceTo(restForwardB) > 1e-5) {
  fail(`sky: Milky Way / camera drifted while idle without user input (delta=${restForwardA.distanceTo(restForwardB)})`);
}
field.dispatch("pointermove", { clientX: 350, clientY: 180, target });
for (let i = 0; i < 30; i += 1) frame(55);
const hoverForward = skyBackdrop.material.uniforms.uCamForward.value.clone();
if (restForwardA.distanceTo(hoverForward) > 1e-5) {
  fail(`sky: Milky Way / camera swayed on pointer hover without dragging (delta=${restForwardA.distanceTo(hoverForward)})`);
}
const fieldRestDist = sky.cameraState().distance;

// Purist UX: wheel events must never zoom the camera in field or intimate views,
// and native HTML5 link dragstart is prevented so the forbidden cursor never appears.
field.dispatch("wheel", { deltaY: -2500, ctrlKey: true, preventDefault: () => {}, target });
for (let i = 0; i < 30; i += 1) frame(56);
if (Math.abs(sky.cameraState().distance - fieldRestDist) > 1e-4) {
  fail(`purist UX: wheel must not zoom field view (expected ${fieldRestDist}, got ${sky.cameraState().distance})`);
}
currentView = "intimate";
currentViewId = "agent-1";
for (let i = 0; i < 150; i += 1) frame(57);
const intimateRestDist = sky.cameraState().distance;
field.dispatch("wheel", { deltaY: -2500, preventDefault: () => {}, target });
for (let i = 0; i < 30; i += 1) frame(58);
if (Math.abs(sky.cameraState().distance - intimateRestDist) > 1e-4) {
  fail(`purist UX: wheel must not zoom intimate view (expected ${intimateRestDist}, got ${sky.cameraState().distance})`);
}
currentView = "field";
currentViewId = "";
sky.settle();
frame(60);
const returnFrame1Dist = sky.cameraState().distance;
const returnFrame1Shift = Math.abs(skyBackdrop.material.uniforms.uViewShift.value.y);
if (Math.abs(returnFrame1Dist - fieldRestDist) < 0.5 || returnFrame1Shift < 0.25) {
  fail(
    `cinematic return: field return snapped on frame 1 (dist=${returnFrame1Dist} vs fieldRestDist=${fieldRestDist}, shiftY=${returnFrame1Shift})`,
  );
}
for (let i = 0; i < 89; i += 1) frame(60);
const returnedFieldDist = sky.cameraState().distance;
if (Math.abs(returnedFieldDist - fieldRestDist) > 0.05) {
  fail(`field return after intimate: expected distance ~${fieldRestDist}, got ${returnedFieldDist}`);
}

let dragStartPrevented = false;
field.dispatch("dragstart", {
  preventDefault: () => {
    dragStartPrevented = true;
  },
});
if (!dragStartPrevented) {
  fail("field must preventDefault() on native dragstart so dragging over a.sigil never shows the forbidden cursor");
}

sigilsRideTheirRings(60, "round trip");
halosFollowTheirSigils(60, "round trip");

// Orbit ring highlight must extinguish when entering a 1:1 (intimate) or circle conversation
// and stay unlit (0) when returning to the Cosmos (field) view without hover.
sky.lightRing(0, true);
for (let i = 0; i < 45; i += 1) frame(60.2);
if (!(dustDisc.material.uniforms.uPlanetLit.value[0] > 0.9)) {
  fail(
    `orbit-lit: expected uPlanetLit[0] > 0.9 when ring 0 is lit in field view, got ${dustDisc.material.uniforms.uPlanetLit.value[0]}`,
  );
}
sky.lean(null, "agent-1");
currentView = "intimate";
currentViewId = "agent-1";
sky.settle();
for (let i = 0; i < 60; i += 1) frame(60.4);
currentView = "field";
currentViewId = "";
sky.settle();
for (let i = 0; i < 60; i += 1) frame(60.6);
for (let k = 0; k < dustDisc.material.uniforms.uPlanetLit.value.length; k += 1) {
  if (dustDisc.material.uniforms.uPlanetLit.value[k] !== 0) {
    fail(
      `orbit-lit: expected uPlanetLit[${k}] === 0 after returning from 1:1 conversation to field view without hover, got ${dustDisc.material.uniforms.uPlanetLit.value[k]}`,
    );
  }
}
sky.lightRing(0, true);
for (let i = 0; i < 45; i += 1) frame(60.8);
sky.lightRing(null, false);
for (let i = 0; i < 85; i += 1) frame(60.9);
if (dustDisc.material.uniforms.uPlanetLit.value[0] !== 0) {
  fail(
    `orbit-lit: expected sky.lightRing(null, false) to clear uPlanetLit[0] to 0, got ${dustDisc.material.uniforms.uPlanetLit.value[0]}`,
  );
}

// Login sky (no `.star` nodes in DOM, only `data-orrery-scene` with the central stellar beacon)
// must paint frame 1 immediately visible (`uFade > 0.5`) and mark the canvas `data-ready`.
const savedStars = stars;
stars = [];
const loginField = element(
  {
    "data-three-module": field.getAttribute("data-three-module"),
    "data-orrery-elevation": "38.00",
    "data-orrery-extent": "4.7000",
    "data-orrery-scene": JSON.stringify({
      rings: [],
      agents: [
        {
          id: "helios",
          name: "KrewOS",
          title: "",
          href: "/login",
          rank: "sun",
          body: "star",
          seed: "krewos-observatory",
          hue: 42,
          energy: 0.62,
          warmth: 0.72,
          rigor: 0.58,
          state: "idle",
          diameter: 1.4,
          hoop: false,
          drift: 0.0,
          orbit: null,
        },
      ],
      circles: [],
      whispers: [],
    }),
  },
  {},
  fieldBox,
);
const loginSky = buildOrrery(THREE, loginField);
loginSky.paint(16, 0);
const loginBodies = findBodyGroups();
const loginSun = loginBodies.get("helios");
if (!loginSun) fail("login sky: central stellar beacon (helios) not built when no .star DOM elements exist");
let loginSunFade = 0;
loginSun.traverse((child) => {
  if (child.material?.uniforms?.uFade !== undefined) {
    loginSunFade = child.material.uniforms.uFade.value;
  }
});
if (!(loginSunFade > 0.5)) {
  fail(`login sky: frame 1 must be immediately visible (uFade > 0.5), got ${loginSunFade}`);
}

// Login sky vertical alignment regression (`mc-birth` scale: 0.6 -> 1 & ResizeObserver caching):
// `.login__card` enters with `animation: mc-birth 640ms` (`scale: 0.6` -> `1.0`). Even if `wakeOrrery()`
// paints frame 1 while `.login__card.getBoundingClientRect()` is scaled to 0.6 (and `ResizeObserver`
// caches `frame`), the 3D Sun must lock immediately to the card's UNTRANSFORMED layout top (`375px`),
// never sitting ~50px too low (`425px`), and must also re-measure when `.login__card` resizes.
{
  const savedView = currentView;
  const savedRO = scope.ResizeObserver;
  currentView = "";
  const observedTargets = [];
  let roCallback = null;
  scope.ResizeObserver = class {
    constructor(cb) {
      roCallback = cb;
    }
    observe(target) {
      observedTargets.push(target);
    }
    disconnect() {}
  };
  const loginViewport = { left: 0, top: 0, width: 1470, height: 868, right: 1470, bottom: 868 };
  loginMainMock = element({ class: "login" }, {}, loginViewport);
  loginMainMock.clientTop = 0;
  // Unscaled layout box: top=375, height=250 (center=500). At `scale: 0.6`, getBoundingClientRect()
  // reports top = 500 - 150/2 = 425, height = 150!
  let cardLayoutTop = 375;
  let cardLayoutHeight = 250;
  let cardScale = 0.6;
  loginCardMock = {
    ...element({ class: "login__card" }, {}),
    get offsetTop() {
      return cardLayoutTop;
    },
    get offsetHeight() {
      return cardLayoutHeight;
    },
    get offsetParent() {
      return loginMainMock;
    },
    getBoundingClientRect() {
      const centerY = cardLayoutTop + cardLayoutHeight * 0.5;
      const scaledH = cardLayoutHeight * cardScale;
      return {
        left: 570,
        top: centerY - scaledH * 0.5,
        width: 330 * cardScale,
        height: scaledH,
        right: 570 + 330 * cardScale,
        bottom: centerY + scaledH * 0.5,
      };
    },
  };
  const realLoginField = element(
    {
      class: "field login__sky",
      "data-three-module": field.getAttribute("data-three-module"),
      "data-orrery-elevation": "38.00",
      "data-orrery-extent": "4.7000",
      "data-orrery-scene": loginField.getAttribute("data-orrery-scene"),
    },
    {},
    loginViewport,
  );
  realLoginField.classList = {
    contains: (cls) => cls === "login__sky" || cls === "field",
  };
  const skyDuringAnim = buildOrrery(THREE, realLoginField);
  skyDuringAnim.paint(16, 0);
  const projAtScale06 = skyDuringAnim.project({ x: 0, y: 0, z: 0 }, 1.4);

  // Compare against a fresh refresh after animation has settled at `scale: 1.0`:
  cardScale = 1.0;
  const skyAfterRefresh = buildOrrery(THREE, realLoginField);
  skyAfterRefresh.paint(16, 0);
  const projAtScale10 = skyAfterRefresh.project({ x: 0, y: 0, z: 0 }, 1.4);

  if (!projAtScale06 || !projAtScale10) {
    fail("login sky: expected project() to return valid screen coordinates for central Sun");
  }
  const expectedSunYPct = ((375 - 52 * 1.618033988749895) / 868) * 100;
  if (Math.abs(projAtScale06.y - projAtScale10.y) > 0.05) {
    fail(
      `login sky: Sun Y differed between initial load at scale=0.6 (${projAtScale06.y.toFixed(3)}%) and refresh at scale=1.0 (${projAtScale10.y.toFixed(3)}%)`,
    );
  }
  if (Math.abs(projAtScale06.y - expectedSunYPct) > 0.1) {
    fail(
      `login sky: expected Sun at ${expectedSunYPct.toFixed(3)}% viewport height above unscaled card, got ${projAtScale06.y.toFixed(3)}%`,
    );
  }

  // Also verify ResizeObserver watches `.login__card` so font swap or error alert growth re-positions the Sun:
  if (!observedTargets.includes(loginCardMock)) {
    fail("login sky: ResizeObserver must observe .login__card to track font/alert layout shifts");
  }
  cardLayoutTop = 355;
  cardLayoutHeight = 290;
  if (roCallback) roCallback();
  for (let i = 1; i <= 90; i += 1) {
    skyAfterRefresh.paint(16 + i * 16, 0);
  }
  const projAfterCardGrow = skyAfterRefresh.project({ x: 0, y: 0, z: 0 }, 1.4);
  const expectedGrownYPct = ((355 - 52 * 1.618033988749895) / 868) * 100;
  if (Math.abs(projAfterCardGrow.y - expectedGrownYPct) > 0.1) {
    fail(
      `login sky: expected Sun to rise to ${expectedGrownYPct.toFixed(3)}% when .login__card grew, got ${projAfterCardGrow.y.toFixed(3)}%`,
    );
  }

  loginCardMock = null;
  loginMainMock = null;
  scope.ResizeObserver = savedRO;
  currentView = savedView;
}
stars = savedStars;

// 3D Genesis Observatory mode: previewing a newborn orbiter spawns `__genesis_preview__`,
// switches morphology live, and restores the field cleanly on `previewGenesis(null)`.
sky.previewGenesis({
  mode: "create",
  rank: "orbiter",
  seed: "atlas",
  morphSeed: "atlas#1",
  hue: 180,
  warmth: 0.6,
  energy: 0.7,
  rigor: 0.5,
});
frame(61);
if (!sky.isActive()) {
  fail("genesis: sky.isActive() must be true while Genesis Observatory preview is active");
}
let genesisGroup = null;
drawn.traverse((object) => {
  if (object.userData && object.userData.agentId === "__genesis_preview__" && object.userData.isCelestialBody) {
    genesisGroup = object;
  }
});
if (!genesisGroup || !genesisGroup.visible) {
  fail("genesis: expected visible 3D __genesis_preview__ celestial body in scene");
}
const genesisImpostor = genesisGroup.children.find((c) => c.material?.uniforms?.uBodyType !== undefined);
if (!genesisImpostor) fail("genesis: expected impostor mesh on __genesis_preview__");
sky.previewGenesis({
  mode: "create",
  rank: "orbiter",
  seed: "casey",
  morphSeed: "casey#2",
  hue: 45,
  warmth: 0.25,
  energy: 0.8,
  rigor: 0.6,
});
const tiltVarA = genesisImpostor.material.uniforms.uTilt.value;
const shadeVarA = genesisImpostor.material.uniforms.uShade.value;
const warmthVarA = genesisImpostor.material.uniforms.uWarmth?.value;
sky.previewGenesis({
  mode: "create",
  rank: "orbiter",
  seed: "casey",
  morphSeed: "casey#5",
  hue: 45,
  warmth: 0.85,
  energy: 0.8,
  rigor: 0.6,
});
const tiltVarB = genesisImpostor.material.uniforms.uTilt.value;
const shadeVarB = genesisImpostor.material.uniforms.uShade.value;
const warmthVarB = genesisImpostor.material.uniforms.uWarmth?.value;
if (
  Math.abs(tiltVarA - tiltVarB) < 1e-4 ||
  Math.abs(shadeVarA - shadeVarB) < 1e-4 ||
  Math.abs((warmthVarA ?? 0) - 0.25) > 1e-4 ||
  Math.abs((warmthVarB ?? 0) - 0.85) > 1e-4
) {
  fail(
    `genesis: telluric variants must vary uTilt (${tiltVarA} vs ${tiltVarB}), uShade (${shadeVarA} vs ${shadeVarB}), and wire uWarmth (${warmthVarA} -> ${warmthVarB})`,
  );
}
if (js62.includes("creatingInGenesis\n        ? 0.25") || !js62.includes("0.422")) {
  fail("genesis: create mode must position the 3D preview body at the top zenith (0.422) above the golden ratio panel, not 0.25");
}
sky.previewGenesis(null);
frame(62);
let lingeringGenesis = false;
drawn.traverse((object) => {
  if (object.userData && object.userData.agentId === "__genesis_preview__") {
    lingeringGenesis = true;
  }
});
if (lingeringGenesis) {
  fail("genesis: previewGenesis(null) must remove __genesis_preview__ from scene");
}

// Reshaping agent-3 (roster_index == 3, where 3 % 7 === 3) into a Gas Giant (uBodyType == 2) or
// Telluric world (uBodyType == 3) must never render planetary rings (uHoop must be 0, uMaxR must be 1.16).
const body3Group = findBodyGroups().get("agent-3");
const body3Impostor = body3Group?.children?.find((c) => c.material?.uniforms?.uBodyType !== undefined);
if (!body3Impostor) fail("genesis edit: agent-3 impostor mesh missing");
let gasGiantSeedFor3 = null;
for (let k = 0; k < 64; k += 1) {
  const candidate = k === 0 ? "agent-3" : `agent-3#${k}`;
  sky.previewGenesis({
    mode: "edit",
    rank: "orbiter",
    seed: "agent-3",
    morphSeed: candidate,
    hue: 180,
    warmth: 0.0,
    energy: 0.5,
    rigor: 1.0,
  });
  if (body3Impostor.material.uniforms.uBodyType.value === 2) {
    gasGiantSeedFor3 = candidate;
    break;
  }
}
if (!gasGiantSeedFor3) fail("genesis edit: could not find Gas Giant morphSeed for agent-3");
if (
  body3Impostor.material.uniforms.uBodyType.value !== 2 ||
  body3Impostor.material.uniforms.uHoop.value !== 0 ||
  Math.abs(body3Impostor.material.uniforms.uMaxR.value - 1.16) > 1e-4 ||
  !body3Impostor.material.fragmentShader.includes("greatSpot") ||
  body3Impostor.material.fragmentShader.includes("rgssOffset")
) {
  fail(
    `genesis edit: Gas Giant on agent-3 (roster_index 3) must swap to BODY_GAS_FRAGMENT without rings (got uBodyType=${body3Impostor.material.uniforms.uBodyType.value}, uHoop=${body3Impostor.material.uniforms.uHoop.value}, uMaxR=${body3Impostor.material.uniforms.uMaxR.value})`,
  );
}
sky.previewGenesis(null);
frame(62.2);

// 3D Circle Observatory Council Conjunction preview (`previewCouncil`):
// While the Circle Console modal is open, `previewCouncil(memberIds)` flies the chosen agents into
// the upper zenith Council Conjunction (`y > 0.5`, studio lighting) and returns cleanly to field
// view on `previewCouncil(null)`.
if (typeof sky.previewCouncil !== "function") {
  fail("circle console: sky must expose previewCouncil(memberIds)");
}
sky.previewCouncil(["agent-0", "agent-2"]);
for (let i = 0; i < 95; i += 1) frame(62.5);
const councilBodies = findBodyGroups();
for (const memberId of ["agent-0", "agent-2"]) {
  const mg = councilBodies.get(memberId);
  if (!mg || !mg.visible || mg.position.y < 0.5) {
    fail(
      `previewCouncil: expected ${memberId} in 3D zenith conjunction (visible=${mg?.visible}, y=${mg?.position.y})`,
    );
  }
}
const excludedBody = councilBodies.get("agent-1");
if (excludedBody && excludedBody.visible) {
  fail("previewCouncil: unselected agent-1 must fade out while previewing council conjunction");
}
sky.previewCouncil(null);
for (let i = 0; i < 95; i += 1) frame(62.8);

// 3D Petrova Line: hidden at rest in field view, ignites into 1 curved orbital arc for 2 members,
// a closed 3-arc orbital loop for 3 members (during circle creation/edit or meridian hover),
// and surges with astrophage activity (`uActivity > 0.3`) when a connected member speaks.
function visiblePetrovaArcs() {
  const arcs = [];
  drawn.traverse((object) => {
    if (object.userData?.isPetrovaArc && object.visible && object.material?.uniforms?.uFade?.value > 0.01) {
      arcs.push(object);
    }
  });
  return arcs;
}
for (let i = 0; i < 60; i += 1) frame(63);
if (visiblePetrovaArcs().length !== 0) {
  fail(`petrova: expected 0 visible arcs at rest in field view, got ${visiblePetrovaArcs().length}`);
}
if (typeof sky.previewCircle !== "function" || typeof sky.lightCircle !== "function") {
  fail("petrova: sky must expose previewCircle(members) and lightCircle(circleId, lit)");
}
sky.previewCircle(["agent-0", "agent-1"]);
for (let i = 0; i < 45; i += 1) frame(64);
const twoMemberArcs = visiblePetrovaArcs();
if (twoMemberArcs.length !== 1) {
  fail(`petrova: expected 1 visible arc for 2 selected members, got ${twoMemberArcs.length}`);
}
const arc0 = twoMemberArcs[0];
if (
  !(arc0.material.uniforms.uControl.value.y > 0.02) ||
  !arc0.material.fragmentShader.includes("petrovaCrimson") ||
  !arc0.material.fragmentShader.includes("scarletCore") ||
  !arc0.material.fragmentShader.includes("incandescentGold") ||
  !arc0.material.fragmentShader.includes("petrovaSparkLayer") ||
  !arc0.material.uniforms.uArcLen ||
  arc0.material.fragmentShader.includes("mix(uColA, uColB")
) {
  fail("petrova: arc must curve in 3D and render the incandescent core + crimson corona + sparkling astrophage swarm");
}
if (arc0.parent && arc0.parent.renderOrder !== 920) {
  fail(`petrova: parent group renderOrder must be 920 so solar/planet corona billboards do not paint over the Petrova line (got ${arc0.parent.renderOrder})`);
}
if (arc0.material.fragmentShader.includes("uniform float uWidth")) {
  fail("petrova: fragmentShader must not redeclare uWidth uniform");
}
if (arc0.material.fragmentShader.includes("pow(")) {
  fail("petrova: fragmentShader must use pure Gaussian products instead of pow() to avoid NaN on zero base in WebGL/ANGLE");
}
const petrovaCodeOnly = arc0.material.fragmentShader.replace(/\/\*[\s\S]*?\*\/|\/\/.*/g, "");
if (/\b(active|sample|filter|common|partition|input|output|resource|subroutine)\b/.test(petrovaCodeOnly)) {
  fail("petrova: fragmentShader must not use GLSL ES 3.00 reserved keywords");
}
const planet1Group = findBodyGroups().get("agent-1");
const planet1Impostor = planet1Group?.children?.find((c) => c.material?.uniforms?.uPetrovaContactA);
if (
  !planet1Impostor ||
  !(planet1Impostor.material.uniforms.uPetrovaContactA.value.w > 0.3) ||
  planet1Impostor.material.uniforms.uPetrovaContactA.value.z !== 1.0 ||
  !planet1Impostor.material.fragmentShader.includes("evalPetrovaSurfaceLight") ||
  !planet1Impostor.material.fragmentShader.includes("evalPetrovaPlanetSplash")
) {
  fail("petrova: connected planet must receive uPetrovaContactA for 3D thermal surface backlighting and spherical bow-shock splash");
}
// Selecting the central Sun + multiple orbiters must never flap or jump connections as planets orbit,
// and endpoints must be anchored on the 2D camera-plane limb so lines never draw across Sun or planet discs.
sky.previewCircle(["agent-0", "agent-1", "agent-2", "agent-3"]);
frame(64.2);
let prevControls = visiblePetrovaArcs().map((a) => a.material.uniforms.uControl.value.clone());
if (prevControls.length !== 3) {
  fail(`petrova: expected 3 solar Petrova plumes for Sun + 3 orbiters, got ${prevControls.length}`);
}
const sunGroupRef = findBodyGroups().get("agent-0");
const sunImpostorRef = sunGroupRef?.children?.find((c) => c.material?.uniforms?.uPetrovaContactA);
if (
  !sunImpostorRef ||
  !(sunImpostorRef.material.uniforms.uPetrovaContactA.value.w > 0.3) ||
  !sunImpostorRef.material.fragmentShader.includes("pSunMix") ||
  !sunImpostorRef.material.fragmentShader.includes("chromoRing") ||
  !sunImpostorRef.material.fragmentShader.includes("sSunFine")
) {
  fail("petrova: connected Sun (Helios) must ignite with crimson photosphere, chromoRing, and astrophage embers");
}
const sunPos = sunGroupRef.position;
const sunRight = skyBackdrop.material.uniforms.uCamRight.value;
const sunUp = skyBackdrop.material.uniforms.uCamUp.value;
for (const arc of visiblePetrovaArcs()) {
  const ds = arc.material.uniforms.uStart.value.clone().sub(sunPos);
  const screenDistSun = Math.hypot(ds.dot(sunRight), ds.dot(sunUp));
  if (screenDistSun < 0.48) {
    fail(`petrova: arc uStart must sit on the camera-plane solar limb, not inside the Sun disc (screenDist=${screenDistSun})`);
  }
}
for (let step = 1; step <= 30; step += 1) {
  frame(64.2 + step * 0.25);
  const curControls = visiblePetrovaArcs().map((a) => a.material.uniforms.uControl.value.clone());
  for (let k = 0; k < curControls.length; k += 1) {
    const jump = curControls[k].distanceTo(prevControls[k]);
    if (jump > 0.15) {
      fail(`petrova: connection ${k} flapped/jumped by ${jump} between consecutive frames`);
    }
  }
  prevControls = curControls;
}
// Petrova Line must never appear in conversation views (`circle` or `intimate`), even if previewCircle or lightCircle was active.
currentView = "circle";
currentViewId = "c1";
frame(64.9);
if (visiblePetrovaArcs().length !== 0) {
  fail(`petrova: must be strictly hidden in circle conversation view, got ${visiblePetrovaArcs().length} visible arcs`);
}
currentView = "intimate";
currentViewId = "agent-1";
frame(64.95);
if (visiblePetrovaArcs().length !== 0) {
  fail(`petrova: must be strictly hidden in intimate conversation view, got ${visiblePetrovaArcs().length} visible arcs`);
}
currentView = "field";
currentViewId = "";
sky.lightCircle("c1", true);
sky.previewCircle(null);
sky.setPresence("agent-1", "speaking");
for (let i = 0; i < 45; i += 1) frame(65);
const threeMemberArcs = visiblePetrovaArcs();
if (threeMemberArcs.length !== 3) {
  fail(`petrova: expected 3 visible arcs in closed orbital loop for 3-member circle c1, got ${threeMemberArcs.length}`);
}
const maxActivity = Math.max(...threeMemberArcs.map((a) => a.material.uniforms.uActivity.value));
if (!(maxActivity > 0.3)) {
  fail(`petrova: speaking member must drive astrophage surge uActivity > 0.3, got ${maxActivity}`);
}
sky.setPresence("agent-1", "idle");
sky.lightCircle("c1", false);
for (let i = 0; i < 90; i += 1) frame(66);
if (visiblePetrovaArcs().length !== 0) {
  fail(`petrova: expected 0 visible arcs after leaving circle hover, got ${visiblePetrovaArcs().length}`);
}

// Two-phase Project Hail Mary Petrova lifecycle:
// Phase 1 (Planet -> Helios): hungry Astrophages leave the planet (uInbound: 0 -> 1, uHead === 0) without igniting Helios yet.
// Phase 2 (Helios -> Planet): arrival at Helios ignites the star and launches the 1.5 MJ return wave (uHead: 0 -> 1) establishing the bidirectional highway.
// Hover-out: if already established, last Astrophages finish draining toward the planetary CO2 nursery (uTail: 0 -> 1); if aborted during Phase 1, recedes without igniting Helios.
if (
  !arc0.material.uniforms.uInbound ||
  !arc0.material.uniforms.uHead ||
  !arc0.material.uniforms.uTail ||
  !arc0.material.fragmentShader.includes("uInbound") ||
  !arc0.material.fragmentShader.includes("uHead") ||
  !arc0.material.fragmentShader.includes("uTail")
) {
  fail("petrova: arc material must expose uInbound, uHead, and uTail uniforms for the two-phase migratory cycle");
}
// Early hover-out during Phase 1 (before reaching Helios) must fade out without ever igniting Helios.
sky.previewCircle(["agent-0", "agent-1"]);
for (let i = 0; i < 5; i += 1) frame(66.02);
if (sunImpostorRef.material.uniforms.uPetrovaContactA.value.w !== 0) {
  fail(`petrova: Helios must not ignite at 80ms while hungry swarm is still in Phase 1 transit from planet, got w=${sunImpostorRef.material.uniforms.uPetrovaContactA.value.w}`);
}
sky.previewCircle(null);
for (let i = 0; i < 25; i += 1) frame(66.05);
if (visiblePetrovaArcs().length !== 0 || sunImpostorRef.material.uniforms.uPetrovaContactA.value.w !== 0) {
  fail("petrova: early hover-out during Phase 1 must dissipate without igniting Helios");
}

sky.previewCircle(["agent-0", "agent-1", "agent-2"]);
for (let i = 0; i < 5; i += 1) frame(66.1);
const earlyArcs = visiblePetrovaArcs();
if (earlyArcs.length !== 2) {
  fail(`petrova: expected 2 emerging Phase 1 arcs 80ms after hover-in, got ${earlyArcs.length}`);
}
for (const a of earlyArcs) {
  const inb = a.material.uniforms.uInbound.value;
  const h = a.material.uniforms.uHead.value;
  const t = a.material.uniforms.uTail.value;
  if (!(inb > 0.08 && inb < 0.55 && h === 0 && t === 0)) {
    fail(`petrova: expected Phase 1 (Planet -> Helios) arc at 80ms to have 0.08 < uInbound < 0.55 and uHead === 0, got uInbound=${inb}, uHead=${h}, uTail=${t}`);
  }
}
const earlySunW = sunImpostorRef.material.uniforms.uPetrovaContactA.value.w;
if (earlySunW !== 0) {
  fail(`petrova: expected Helios ignition w === 0 at 80ms before Phase 1 swarm arrives, got ${earlySunW}`);
}
for (let i = 0; i < 23; i += 1) frame(66.2);
for (const a of visiblePetrovaArcs()) {
  const inb = a.material.uniforms.uInbound.value;
  const h = a.material.uniforms.uHead.value;
  if (!(inb >= 0.99 && h > 0.15 && h < 0.85)) {
    fail(`petrova: expected Phase 2 (Helios -> Planet) return wave at 448ms to have uInbound >= 0.99 and 0.15 < uHead < 0.85, got uInbound=${inb}, uHead=${h}`);
  }
}
if (!(sunImpostorRef.material.uniforms.uPetrovaContactA.value.w > 0.15)) {
  fail(`petrova: expected Helios to ignite once Phase 1 swarm arrives (w > 0.15 at 448ms), got ${sunImpostorRef.material.uniforms.uPetrovaContactA.value.w}`);
}
for (let i = 0; i < 17; i += 1) frame(66.3);
for (const a of visiblePetrovaArcs()) {
  if (
    !(
      a.material.uniforms.uInbound.value >= 0.99 &&
      a.material.uniforms.uHead.value >= 0.99 &&
      a.material.uniforms.uTail.value === 0
    )
  ) {
    fail(`petrova: expected full bidirectional arc after 720ms, got uInbound=${a.material.uniforms.uInbound.value}, uHead=${a.material.uniforms.uHead.value}, uTail=${a.material.uniforms.uTail.value}`);
  }
}
if (
  !(sunImpostorRef.material.uniforms.uPetrovaContactA.value.w > 0.9) ||
  !(planet1Impostor.material.uniforms.uPetrovaContactA.value.w > 0.9)
) {
  fail("petrova: expected Helios and connected planet Petrova contact w > 0.9 after full propagation");
}
// Switching members from [0, 1, 2] to [0, 1, 3] keeps 0->1 steady, drains 0->2 toward planet 2, and starts Phase 1 (Planet 3 -> Helios) on 0->3.
sky.previewCircle(["agent-0", "agent-1", "agent-3"]);
for (let i = 0; i < 10; i += 1) frame(66.4);
const switchArcs = visiblePetrovaArcs();
if (switchArcs.length !== 3) {
  fail(`petrova: expected 3 visible arcs during circle switch (1 steady, 1 draining, 1 Phase-1 inbound), got ${switchArcs.length}`);
}
const hasSteadyArc = switchArcs.some(
  (a) =>
    a.material.uniforms.uInbound.value >= 0.99 &&
    a.material.uniforms.uHead.value >= 0.99 &&
    a.material.uniforms.uTail.value === 0,
);
const hasDrainingArc = switchArcs.some(
  (a) =>
    a.material.uniforms.uHead.value >= 0.99 &&
    a.material.uniforms.uTail.value > 0.1 &&
    a.material.uniforms.uTail.value < 0.85,
);
const hasPropagatingArc = switchArcs.some(
  (a) =>
    a.material.uniforms.uInbound.value > 0.1 &&
    a.material.uniforms.uInbound.value < 0.85 &&
    a.material.uniforms.uHead.value === 0 &&
    a.material.uniforms.uTail.value === 0,
);
if (!hasSteadyArc || !hasDrainingArc || !hasPropagatingArc) {
  fail(
    `petrova: expected per-planet continuity (steady=${hasSteadyArc}, draining=${hasDrainingArc}, inbound=${hasPropagatingArc})`,
  );
}
for (let i = 0; i < 35; i += 1) frame(66.5);
if (visiblePetrovaArcs().length !== 2) {
  fail(`petrova: expected 2 visible arcs after deselected planet finished draining, got ${visiblePetrovaArcs().length}`);
}
// Hover-out drains established arcs from Helios toward the planet's CO2 nursery (uTail 0 -> 1) and calms Helios progressively.
sky.previewCircle(null);
for (let i = 0; i < 10; i += 1) frame(66.6);
const drainingOutArcs = visiblePetrovaArcs();
if (drainingOutArcs.length !== 2) {
  fail(`petrova: expected 2 draining arcs 160ms after hover-out, got ${drainingOutArcs.length}`);
}
for (const a of drainingOutArcs) {
  const t = a.material.uniforms.uTail.value;
  if (!(a.material.uniforms.uHead.value >= 0.99 && t > 0.1 && t < 0.85)) {
    fail(`petrova: expected draining arc at 160ms after hover-out to have 0.1 < uTail < 0.85, got uTail=${t}`);
  }
}
const drainingSunW = sunImpostorRef.material.uniforms.uPetrovaContactA.value.w;
if (!(drainingSunW > 0.1 && drainingSunW < 0.9)) {
  fail(`petrova: expected Helios ignition w to calm progressively at 160ms after hover-out, got ${drainingSunW}`);
}
for (let i = 0; i < 45; i += 1) frame(66.7);
if (
  visiblePetrovaArcs().length !== 0 ||
  sunImpostorRef.material.uniforms.uPetrovaContactA.value.w !== 0 ||
  planet1Impostor.material.uniforms.uPetrovaContactA.value.w !== 0
) {
  fail("petrova: expected 0 visible arcs and 0 Petrova contact weights after hover-out drain completes");
}

// ---- GPU Optimization & 60 FPS Anti-Aliased Rendering Contracts ----
// 1. Renderer disables hardware MSAA (antialias: false; all bodies, rings, corona, orbit lines, debris, and Petrova plumes
//    use analytical shader anti-aliasing) and stencil buffer (stencil: false), caps DPR at [1.0, 1.5] without 1x supersampling,
//    scales skyCacheTarget in physical device pixels, and dynamically steps DPR down/up via the Frame-Time Governor.
if (lastRendererOpts?.antialias !== false || lastRendererOpts?.stencil !== false) {
  fail(`gpu-opt: WebGLRenderer must set antialias: false and stencil: false, got ${JSON.stringify(lastRendererOpts)}`);
}
if (Math.abs(lastPixelRatio - 1.0) > 1e-4) {
  fail(`gpu-opt: expected native DPR 1.0 when window.devicePixelRatio === 1 (no 1x supersampling), got ${lastPixelRatio}`);
}
scope.window.devicePixelRatio = 2;
frame(66.8);
if (Math.abs(lastPixelRatio - 1.5) > 1e-4) {
  fail(`gpu-opt: expected DPR capped at 1.5 when window.devicePixelRatio === 2, got ${lastPixelRatio}`);
}
const skyCacheTex2x = skyBackdrop.material.uniforms.uSkyCacheTex?.value;
if (skyCacheTex2x && skyCacheTex2x.image && skyCacheTex2x.image.width !== Math.round(fieldBox.width * 1.5)) {
  fail(
    `gpu-opt: skyCacheTarget must scale by pixelRatio (expected width=${Math.round(fieldBox.width * 1.5)}, got ${skyCacheTex2x.image.width})`,
  );
}
scope.window.devicePixelRatio = 3;
frame(66.85);
if (Math.abs(lastPixelRatio - 1.5) > 1e-4) {
  fail(`gpu-opt: expected DPR capped at 1.5 when window.devicePixelRatio === 3, got ${lastPixelRatio}`);
}
// Dynamic Frame-Time DPR Governor: sustained > 22.5 ms active frames step DPR down toward 1.0 floor, then recover smoothly.
sky.lightRing(0, true);
for (let i = 0; i < 48; i += 1) {
  frameTime += 30;
  sky.paint(frameTime, 66.86);
}
if (!(lastPixelRatio < 1.35 && lastPixelRatio >= 1.0)) {
  fail(`gpu-opt: Frame-Time DPR Governor must step DPR down under sustained 30ms active frames (expected in [1.0, 1.35), got ${lastPixelRatio})`);
}
for (let i = 0; i < 140; i += 1) {
  frameTime += 14;
  sky.paint(frameTime, 66.87);
}
sky.lightRing(null, false);
for (let i = 0; i < 40; i += 1) frame(66.88);
if (Math.abs(lastPixelRatio - 1.5) > 1e-4) {
  fail(`gpu-opt: Frame-Time DPR Governor must recover back to 1.5 once frame times calm down (got ${lastPixelRatio})`);
}
scope.window.devicePixelRatio = 1;
frame(66.9);
if (!js62.includes("Math.min(window.devicePixelRatio || 1, 1.5)")) {
  fail("gpu-opt: pixelRatio must cap base DPR with Math.min(window.devicePixelRatio || 1, 1.5)");
}
if (
  !discFrag.includes("length(vec2(dFdx(r), dFdy(r)))") ||
  discFrag.includes("fwidth(r)") ||
  !discFrag.includes("uInnerRadius - aaWidth")
) {
  fail("gpu-opt: DISC_FRAGMENT must use isotropic Euclidean length(vec2(dFdx(r), dFdy(r))) instead of L1 fwidth(r) and guard uInnerRadius against premature inner-cavity discard");
}

// 2. Tight annular dustDisc geometry (world-space inner hole >= 0.85 cutting out Helios center, outer radius matching maxR)
//    + FrontSide culling + <= 11 discNoise3 calls across DISC_FRAGMENT (down from 22 per pixel).
const dustGeoPos = dustDisc.geometry.getAttribute("position");
if (!dustGeoPos || dustGeoPos.count <= 4) {
  fail(`gpu-opt: dustDisc must use an annular RingGeometry to avoid corner/inner-hole discard overdraw (vertex count=${dustGeoPos?.count})`);
}
let minDustWorldR = Infinity;
let maxDustWorldR = 0;
for (let vi = 0; vi < dustGeoPos.count; vi += 1) {
  const vx = dustGeoPos.getX(vi) * dustDisc.scale.x;
  const vy = dustGeoPos.getY(vi) * dustDisc.scale.y;
  const vr = Math.hypot(vx, vy);
  if (vr < minDustWorldR) minDustWorldR = vr;
  if (vr > maxDustWorldR) maxDustWorldR = vr;
}
const expectedDiscMaxR = Math.max(dustDisc.material.uniforms.uOuterRadius.value * 1.65, 7.2);
if (!(minDustWorldR >= 0.85 && maxDustWorldR <= expectedDiscMaxR + 0.25)) {
  fail(
    `gpu-opt: dustDisc RingGeometry must tightly bound the active belt [>=0.85, <=${(expectedDiscMaxR + 0.25).toFixed(2)}], got [${minDustWorldR.toFixed(2)}, ${maxDustWorldR.toFixed(2)}]`,
  );
}
const mainDiscBody = discFrag.slice(discFrag.indexOf("void main()"));
const hasDiscFbm4 = /\bdiscFbm4\s*\(/.test(mainDiscBody);
const hasDiscFbm3 = /\bdiscFbm3\s*\(/.test(mainDiscBody);
const fbm2Calls = (mainDiscBody.match(/\bdiscFbm2\s*\(/g) || []).length;
const fbm4Calls = (mainDiscBody.match(/\bdiscFbm4\s*\(/g) || []).length;
const fbm3Calls = (mainDiscBody.match(/\bdiscFbm3\s*\(/g) || []).length;
const rawNoiseCalls = (mainDiscBody.match(/\bdiscNoise3\s*\(/g) || []).length;
const totalDiscLookups = fbm4Calls * 4 + fbm3Calls * 3 + fbm2Calls * 2 + rawNoiseCalls;
if (!hasDiscFbm4 || hasDiscFbm3 || totalDiscLookups > 11) {
  fail(
    `gpu-opt: DISC_FRAGMENT main() must use <= 11 3D noise lookups per pixel (got ${totalDiscLookups}: fbm4=${fbm4Calls}, fbm3=${fbm3Calls}, fbm2=${fbm2Calls}, noise3=${rawNoiseCalls})`,
  );
}
if (dustDisc.material.side !== THREE.FrontSide) {
  fail("gpu-opt: dustDisc must use THREE.FrontSide");
}

// 3. Fewer asteroids (400) with high-poly subdivided icosahedron geometry (162 indexed vertices / 320 triangles) + 2400 debris points + FrontSide culling to prevent silhouette shimmering.
const rockGeoPos = asteroidBelt.geometry.getAttribute("position");
const rockGeoIdx = asteroidBelt.geometry.index;
if (asteroidBelt.count !== 400) {
  fail(`gpu-opt: asteroidBelt count must be 400, got ${asteroidBelt.count}`);
}
if (!rockGeoIdx || !rockGeoPos || rockGeoPos.count !== 162 || rockGeoIdx.count !== 960) {
  fail(`gpu-opt: asteroidBelt must use an indexed subdivision-2 icosahedron (162 vertices, 960 indices / 320 triangles; got vertices=${rockGeoPos?.count}, indices=${rockGeoIdx?.count})`);
}
if (asteroidBelt.material.side !== THREE.FrontSide) {
  fail("gpu-opt: asteroidBelt must use THREE.FrontSide so backfaces of 400 rocks are hardware-culled");
}
const debrisPosAttr = debrisBelt.geometry.getAttribute("position");
if (!debrisPosAttr || debrisPosAttr.count !== 2400) {
  fail(`gpu-opt: debrisBelt count must be 2400, got ${debrisPosAttr?.count}`);
}

// 4. Precomputed 3D noise texture LUT (uNoiseTex) + CPU-precomputed planet angles (uPlanetDirAngle) + radial pre-filtering.
if (!dustDisc.material.uniforms.uNoiseTex?.value || !skyBackdrop.material.uniforms.uNoiseTex?.value) {
  fail("gpu-opt: skyBackdrop and dustDisc must bind precomputed 3D noise LUT uniform uNoiseTex");
}
if (
  !dustDisc.material.uniforms.uPlanetDirAngle?.value ||
  !asteroidBelt.material.uniforms.uPlanetDirAngle?.value ||
  !debrisBelt.material.uniforms.uPlanetDirAngle?.value
) {
  fail("gpu-opt: disc, asteroid, and debris shaders must receive CPU-precomputed uPlanetDirAngle uniform array");
}
if (discFrag.includes("atan(planetPos.y, planetPos.x)")) {
  fail("gpu-opt: DISC_FRAGMENT must use CPU-precomputed uPlanetDirAngle instead of per-pixel atan(planetPos.y, planetPos.x)");
}

// 5. Tight polygon impostor disc geometry + analytical fwidth() limb anti-aliasing + LOD-adaptive corona/atmosphere/normal steps + hoisted ring noise.
const sunImpostorPos = sunImpostor.geometry.getAttribute("position");
if (!sunImpostorPos || sunImpostorPos.count <= 4) {
  fail(`gpu-opt: celestial body impostors must use a tight polygonal disc geometry instead of a 4-vertex square quad (vertices=${sunImpostorPos?.count})`);
}
if (sunFrag.includes("for (int k = -1; k <= 1; k++)")) {
  fail("gpu-opt: voronoi3D must use a 2x2x2 lattice (8 cells) instead of 3x3x3 (27 cells)");
}
if (
  sunFrag.includes("xOff = x - 0.5") ||
  sunFrag.includes("0.08 + 0.84") ||
  !sunFrag.includes("- 0.5) * 0.45")
) {
  fail("helios: voronoi3D 2x2x2 lattice must center feature-point jitter around 0.0 on cube corners to avoid polygonal lattice seams on the photosphere");
}
if (
  sunFrag.includes("dirN * radialFlow") ||
  sunFrag.includes("atan(cPos.y, cPos.x)") ||
  sunFrag.includes("abs(dirN.z)") ||
  !sunFrag.includes("cDir * (12.4 - h * 1.85)") ||
  !sunFrag.includes("screenLimbAngle") ||
  !sunFrag.includes("abs(viewZ)")
) {
  fail("helios: solar corona must keep a constant fibrous radial streamer frequency without unbounded dirN * radialFlow Nyquist aliasing or 3D-tumbling atan(cPos.y, cPos.x) limb poles");
}
if (
  !sunFrag.includes("onDisk ? 3 : 7") ||
  !sunFrag.includes("onDisk ? 2 : 5") ||
  !sunFrag.includes("evalBlackbody") ||
  !sunFrag.includes("fwidth(dPerp)") ||
  !gasFrag.includes("planetHit.x > 0.0 ? 4 : 6") ||
  !gasFrag.includes("planetHit.x > 0.0 ? 2 : 4") ||
  !rockyFrag.includes("planetHit.x > 0.0 ? 4 : 6") ||
  !ringedFrag.includes("planetHit.x > 0.0 ? 4 : 6")
) {
  fail("gpu-opt: specialized shaders must adapt solar corona steps (3/7 close-up, 2/5 distant LOD) and planetary atmosphere steps (4/6 close-up, 2/4 distant LOD) while keeping evalBlackbody and fwidth(dPerp)");
}
const rgssLoopSlice = ringedFrag.slice(
  ringedFrag.indexOf("for (int tap = 0; tap < 4; tap++)"),
  ringedFrag.indexOf("float bandEnvelope = envSum * 0.25;"),
);
if (!rgssLoopSlice || rgssLoopSlice.includes("fbm3_vol(")) {
  fail("gpu-opt: BODY_RINGED_FRAGMENT must hoist fbm3_vol out of the 4-tap RGSS ring loop");
}
if (sunImpostor.material.uniforms.uUseSunCache !== undefined) {
  fail("gpu-opt: Helios must render directly at native resolution without low-res uUseSunCache throttling");
}

// 5b. Rock-solid 60 FPS VSync Frame Governor + Bulletproof 0 FPS Pause in 60_constellation.js:
//     - 0 FPS when document.hidden, blurred (!windowFocused / !document.hasFocus()), or ANY Frameless Split tool console open (incl. Diff)
//     - followOrbit() refuses to schedule rAF while paused
//     - Exact 60 FPS VSync pacing (13.5 ms gate: every 4th VSync on 240 Hz = 60.0 FPS with zero 3:4 judder,
//       every VSync on 60 Hz = 60.0 FPS, zero setTimeout throttling)
{
  let govHidden = false;
  let govFocused = true;
  let govSplitConsole = false;
  let govDiffOpen = false;
  let govView = "field";
  let govSkyActive = false;
  let govSkyPaints = 0;
  let govPaintReturn = true;
  let govNow = 1000;
  const govRafs = [];
  const govTimers = [];
  let nextTimerId = 1;
  let nextRafId = 1;

  const govScope = {
    Math,
    Number,
    Boolean,
    Array,
    WeakMap,
    Set,
    parseFloat,
    performance: { now: () => govNow },
    document: {
      get hidden() {
        return govHidden;
      },
      hasFocus: () => govFocused,
    },
    cosmosData: (name) => (name === "data-view" ? govView : ""),
    $: (sel) => {
      if (sel.includes("[data-diff-dialog][open]") && govDiffOpen) return {};
      if (sel.includes("[data-terminal-dialog][open]")) return govSplitConsole ? {} : null;
      if (sel === "[data-field]") return field;
      if (sel === "[data-constellation]") return constellation;
      return null;
    },
    $$: (sel) => (sel.includes(".star") ? stars : []),
    orreryView: () => ({
      isActive: () => govSkyActive,
      paint: () => {
        govSkyPaints += 1;
        return govPaintReturn;
      },
      project: (w, d) => sky.project(w, d),
      agentWorld: (id) => sky.agentWorld(id),
    }),
    starOf: () => null,
    cssEscape: (v) => v,
    requestAnimationFrame: (cb) => {
      const id = nextRafId++;
      govRafs.push({ id, cb });
      return id;
    },
    cancelAnimationFrame: (id) => {
      const idx = govRafs.findIndex((r) => r.id === id);
      if (idx >= 0) govRafs.splice(idx, 1);
    },
    setTimeout: (cb, delay) => {
      const id = nextTimerId++;
      govTimers.push({ id, cb, due: govNow + Math.max(0, delay || 0) });
      return id;
    },
    clearTimeout: (id) => {
      const idx = govTimers.findIndex((t) => t.id === id);
      if (idx >= 0) govTimers.splice(idx, 1);
    },
  };
  vm.createContext(govScope);
  const govSlice = js60.slice(
    js60.indexOf("/* ---- orrery: the script turns"),
    js60.indexOf("/** Lean the camera toward"),
  );
  vm.runInContext(`${govSlice}\nthis.gov = { followOrbit, stepOrbit, markSkyActive, clearScheduledOrbit };`, govScope);
  const { followOrbit: govFollow, markSkyActive: govMarkActive } = govScope.gov;

  const flushDue = (dtMs) => {
    govNow += dtMs;
    const dueTimers = govTimers.filter((t) => t.due <= govNow);
    for (const t of dueTimers) {
      const idx = govTimers.indexOf(t);
      if (idx >= 0) govTimers.splice(idx, 1);
      t.cb();
    }
    const pendingRafs = govRafs.splice(0);
    for (const r of pendingRafs) r.cb(govNow);
  };

  // On 240 Hz monitor (4.17 ms VSync ticks): 13.5 ms gate renders cleanly every 4th VSync (exact 60.0 FPS,
  // avoiding 30% GPU 240 FPS burn and avoiding 12.5 ms 3:4 judder).
  govSkyActive = true;
  govMarkActive();
  govFollow();
  flushDue(4.17); // paint #1 at t=1004.17
  flushDue(4.17); // +4.17 (< 13.5) -> skip
  flushDue(4.17); // +8.34 (< 13.5) -> skip
  flushDue(4.17); // +12.51 (< 13.5) -> skip (cleanly avoids 3:4 judder!)
  flushDue(4.17); // +16.68 (>= 13.5) -> paint #2
  if (govSkyPaints !== 2 || govRafs.length !== 1 || govTimers.length !== 0) {
    fail(`governor: expected exact 60 FPS VSync on 240 Hz (2 paints over 5 VSyncs, zero timers), got paints=${govSkyPaints}, rafs=${govRafs.length}, timers=${govTimers.length}`);
  }

  // On 60 Hz monitor (16.67 ms VSync ticks) in calm field & intimate views: renders every VSync (60 FPS, zero setTimeout).
  govSkyActive = false;
  govNow += 2000;
  govSkyPaints = 0;
  flushDue(16.67);
  flushDue(16.67);
  if (govSkyPaints !== 2 || govRafs.length !== 1 || govTimers.length !== 0) {
    fail(`governor: calm field must run at smooth 60 FPS VSync without setTimeout throttling (paints=${govSkyPaints}, rafs=${govRafs.length}, timers=${govTimers.length})`);
  }

  govView = "intimate";
  govSkyPaints = 0;
  flushDue(16.67);
  if (govSkyPaints !== 1 || govRafs.length !== 1 || govTimers.length !== 0) {
    fail(`governor: calm intimate view must run at smooth 60 FPS VSync without setTimeout throttling (paints=${govSkyPaints}, rafs=${govRafs.length}, timers=${govTimers.length})`);
  }

  // Unfocused window -> 0 FPS complete halt AND followOrbit() refuses to schedule rAF.
  govFocused = false;
  flushDue(16.67);
  const paintsWhileBlurred = govSkyPaints;
  govFollow();
  if (govRafs.length !== 0 || govTimers.length !== 0) {
    fail(`governor: followOrbit() while unfocused must NOT schedule rAF or timer (rafs=${govRafs.length}, timers=${govTimers.length})`);
  }
  flushDue(500);
  if (govSkyPaints !== paintsWhileBlurred || govRafs.length !== 0 || govTimers.length !== 0) {
    fail(`governor: blurred window (!document.hasFocus()) must halt to 0 FPS (rafs=${govRafs.length}, timers=${govTimers.length})`);
  }

  // Hidden tab -> 0 FPS complete halt AND followOrbit() refuses to schedule rAF.
  govFocused = true;
  govHidden = true;
  govFollow();
  if (govRafs.length !== 0 || govTimers.length !== 0) {
    fail(`governor: hidden tab must halt immediately at 0 FPS (rafs=${govRafs.length}, timers=${govTimers.length})`);
  }

  // Open Frameless Split tool console (including Diff console!) -> 0 FPS complete halt.
  govHidden = false;
  govSplitConsole = true;
  govFollow();
  if (govRafs.length !== 0 || govTimers.length !== 0) {
    fail(`governor: open Frameless Split console must halt WebGL loop to 0 FPS (rafs=${govRafs.length}, timers=${govTimers.length})`);
  }
  govSplitConsole = false;
  govDiffOpen = true;
  govFollow();
  if (govRafs.length !== 0 || govTimers.length !== 0) {
    fail(`governor: open Frameless Split diff console must halt WebGL loop to 0 FPS (rafs=${govRafs.length}, timers=${govTimers.length})`);
  }

  // Closing split console + followOrbit resumes immediately; when paint() returns false, loop halts cleanly.
  govDiffOpen = false;
  govPaintReturn = false;
  const beforeStatic = govSkyPaints;
  govFollow();
  flushDue(16);
  if (govSkyPaints !== beforeStatic + 1 || govRafs.length !== 0 || govTimers.length !== 0) {
    fail(`governor: once sky.paint returns false (settled reduced-motion off-field), loop must halt at 0 FPS after painting 1 pose (paints=${govSkyPaints - beforeStatic}, rafs=${govRafs.length}, timers=${govTimers.length})`);
  }
}

// 6. Zero redundant DOM style mutations when projected coordinates are unchanged (e.g. stationary Sun in field view).
const sunStarEl = stars.find((s) => s.hasAttribute("data-sun"));
if (sunStarEl) {
  frame(67);
  sunStarEl.resetStyleWrites();
  frame(67.5);
  if (sunStarEl.styleWrites !== 0) {
    fail(`gpu-opt: stationary sun star element must incur 0 redundant style.setProperty writes per frame, got ${sunStarEl.styleWrites}`);
  }
}

// 7. Wide aspect-ratio framing & label culling:
// - Even on a wide/low viewport (1920x640), the outermost orbiter at the bottom of its orbit (6 o'clock, z = +maxRadius)
//   projects with enough vertical clearance (>= 88 px from starsBox.bottom) for its half-body + name + title.
// - Field view applies an upward optical centering shift (FIELD_SHIFT_Y_RATIO ~ 0.035) so the sun projects slightly above 50% y.
// - `cullLabels` measures both `.sigil__name` and `.sigil__title` widths.
if (!js60.includes('$(".sigil__title", star)')) {
  fail("cullLabels: must measure .sigil__title width in addition to .sigil__name width");
}
{
  const savedFieldBox = { ...fieldBox };
  const savedStarsBox = { ...starsBox };
  Object.assign(fieldBox, { left: 0, top: 0, width: 1920, height: 640, right: 1920, bottom: 640 });
  Object.assign(starsBox, { left: 240, top: 0, width: 1440, height: 640, right: 1680, bottom: 640 });
  for (let i = 0; i < 120; i += 1) frame(68);
  const sunSeen = sky.project({ x: 0, y: 0, z: 0 }, 1.4);
  if (!sunSeen || !(sunSeen.y < 48.0 && sunSeen.y > 44.0)) {
    fail(`framing: expected optical vertical centering of sun in [44%, 48%], got y=${sunSeen?.y}%`);
  }
  const maxRadius = Math.max(...orbiters().map((s) => parseFloat(s.style.getPropertyValue("--ring-r")) || 3.25));
  const bottomSeen = sky.project({ x: 0, y: 0, z: maxRadius }, 0.72 * 1.24);
  const bottomPxFromEdge = starsBox.height * (1 - bottomSeen.y / 100);
  const neededPx = bottomSeen.px / 2 + 44;
  if (!(bottomPxFromEdge >= neededPx)) {
    fail(
      `framing: outermost orbiter at 6 o'clock on wide 1920x640 viewport is too close to bottom edge (${bottomPxFromEdge.toFixed(1)}px available < ${neededPx.toFixed(1)}px needed for half-body + name + title)`,
    );
  }
  Object.assign(fieldBox, savedFieldBox);
  Object.assign(starsBox, savedStarsBox);
}

// 8. craftPersonaSeed strips only trailing `#<digits>` variant suffixes (preserving `C#`, `#ops`, `#123`).
if (craftPersonaSeed("C# Architect", "sun", 0.5, null, null, 0) !== "C# Architect") {
  fail("craftPersonaSeed must preserve non-numeric `#` in `C# Architect`");
}
if (craftPersonaSeed("C# Architect", "sun", 0.5, null, null, 3) !== "C# Architect#3") {
  fail("craftPersonaSeed must append variant suffix to `C# Architect` without truncating at `C#`");
}
if (craftPersonaSeed("C# Architect#7", "sun", 0.5, null, null, 2) !== "C# Architect#2") {
  fail("craftPersonaSeed must strip only trailing `#7` from `C# Architect#7`");
}
if (craftPersonaSeed("#ops", "sun", 0.5, null, null, 0) !== "#ops") {
  fail("craftPersonaSeed must preserve `#ops` when base before `#` would be empty");
}
if (craftPersonaSeed("#123", "sun", 0.5, null, null, 0) !== "#123") {
  fail("craftPersonaSeed must preserve `#123` when base before `#` would be empty");
}
for (let i = 0; i < 64; i += 1) {
  for (const rank of ["sun", "orbiter"]) {
    const shape = sigilShape3D(`agent-${i}`, rank, 0.5);
    if (shape.moons.length > 1) {
      fail(`sigilShape3D must yield at most 1 moon for agent-${i} (${rank}), got ${shape.moons.length}`);
    }
  }
}
{
  const s0 = craftPersonaSeed("nova", "orbiter", 0.5, "ringed", 0, 0);
  if (sigilShape3D(s0, "orbiter", 0.5).moons.length !== 0) {
    fail("craftPersonaSeed must craft a 0-moon ringed orbiter");
  }
  const s1 = craftPersonaSeed("nova", "orbiter", 0.5, "ringed", 1, 0);
  if (sigilShape3D(s1, "orbiter", 0.5).moons.length !== 1) {
    fail("craftPersonaSeed must craft a 1-moon ringed orbiter");
  }
}

// 9. Stellar veil (`DISC_FRAGMENT`) isotropy at initial load / reload (`uClock = 0`):
// - `discNoise3` must evaluate a 3D tetrahedral Simplex kernel (`discHash33`, `0.33333333`, `0.16666667`)
//   instead of axis-aligned cubic lattice value noise, eliminating 90-degree rectangular pillows.
// - `DISC_M3` must be a non-degenerate orthonormal 3D rotation with zero axis-aligned zeros (`|m_ij| >= 0.08`),
//   preventing `x' = -0.80 * y` horizontal brick stacking on the `z = const` disc plane.
// - `angMacro`, `angMed`, and `angFine` must carry distinct non-zero initial angular phase offsets at `uClock = 0`
//   (pairwise separated by >= 1.5 rad mod 2*PI), and `qVein` must rotate away from raw `rotMed`, while keeping
//   `shadowCone` intact and bounding `visOuterR` smoothly inside `maxR` via `rimGuard * rimGuard`.
{
  const noise3Match = discFrag.match(/float\s+discNoise3\s*\(\s*vec3\s+\w+\s*\)\s*\{([\s\S]*?)\n\s*\}/);
  if (
    !noise3Match ||
    !noise3Match[1].includes("discHash33") ||
    !noise3Match[1].includes("0.33333333") ||
    !noise3Match[1].includes("0.16666667") ||
    noise3Match[1].includes("texture2D(uNoiseTex")
  ) {
    fail(
      "stellar-veil: discNoise3 must use isotropic 3D tetrahedral Simplex noise (discHash33 + F3/G3 skew) rather than cubic-lattice uNoiseTex value noise",
    );
  }
  const m3Match = discFrag.match(/const\s+mat3\s+DISC_M3\s*=\s*mat3\s*\(([^)]+)\)/);
  if (!m3Match) {
    fail("stellar-veil: DISC_M3 mat3 definition not found in DISC_FRAGMENT");
  }
  const m3Vals = m3Match[1]
    .split(",")
    .map((s) => parseFloat(s.trim()))
    .filter((n) => Number.isFinite(n));
  if (m3Vals.length !== 9 || m3Vals.some((v) => Math.abs(v) < 0.08)) {
    fail(
      `stellar-veil: DISC_M3 must have 9 non-zero entries (|m_ij| >= 0.08) so no octave projects onto an axis-aligned line; got [${m3Vals.join(", ")}]`,
    );
  }
  for (let c = 0; c < 3; c += 1) {
    const len = Math.hypot(m3Vals[c * 3], m3Vals[c * 3 + 1], m3Vals[c * 3 + 2]);
    if (Math.abs(len - 1.0) > 1e-3) {
      fail(`stellar-veil: DISC_M3 column ${c} must have unit length, got ${len}`);
    }
  }
  const phaseOf = (name) => {
    const re = new RegExp(`float\\s+${name}\\s*=\\s*theta\\s*\\+\\s*([0-9]+\\.[0-9]+)\\s*\\+\\s*uClock`);
    const m = discFrag.match(re);
    return m ? parseFloat(m[1]) : null;
  };
  const pMacro = phaseOf("angMacro");
  const pMed = phaseOf("angMed");
  const pFine = phaseOf("angFine");
  if (pMacro === null || pMed === null || pFine === null) {
    fail(
      `stellar-veil: angMacro, angMed, and angFine must include deterministic non-zero initial phase offsets at uClock=0 (got ${pMacro}, ${pMed}, ${pFine})`,
    );
  }
  const angDist = (a, b) => {
    const d = Math.abs(a - b) % (Math.PI * 2);
    return Math.min(d, Math.PI * 2 - d);
  };
  if (
    angDist(pMacro, pMed) < 1.5 ||
    angDist(pMed, pFine) < 1.5 ||
    angDist(pMacro, pFine) < 1.5
  ) {
    fail(
      `stellar-veil: initial angular phases (${pMacro}, ${pMed}, ${pFine}) must be separated by >= 1.5 rad mod 2*PI`,
    );
  }
  if (
    /qVein\s*=\s*vec3\s*\(\s*rotMed/.test(discFrag) ||
    !discFrag.includes("visOuterR") ||
    !discFrag.includes("rimGuard * rimGuard") ||
    !discFrag.includes("shadowCone")
  ) {
    fail(
      "stellar-veil: DISC_FRAGMENT must rotate qVein away from raw rotMed, soften outer ellipse via visOuterR + rimGuard * rimGuard, and preserve shadowCone",
    );
  }
}

// 10. Constellation morphing on error notice (`showRejection`) or in-place `refreshView`:
// - Reusing `<li class="star">` across `morphConstellation` overwrites `style` via `copyAttributes`
//   with SSR rest coordinates (`--x:50.00;--y:50.00` in DM / Circle, or `t=0` in Field).
// - `morphConstellation` MUST invalidate `placeOrbits` memoization (`lastPlaceSig` / `lastStarFirst` / `labelFrame`)
//   and `labelWidths`, and `navigate()` MUST synchronously re-project stars even when `!document.hasFocus()`
//   or a fullscreen console is open (so labels never strand at `y = 50%` on `missing_byok` / `turn_in_progress` / `502`).
{
  const js10 = fs.readFileSync(path.join(root, "src/js/10_core.js"), "utf8");
  const copyAttrsFn = js10.slice(
    js10.indexOf("function copyAttributes("),
    js10.indexOf("function starOf("),
  );
  const morphSlice = js60.slice(
    js60.indexOf("let navigationTicket = 0;"),
    js60.indexOf("/* ---- orrery: the script turns"),
  );
  const navSlice = js60.slice(
    js60.indexOf("function settleCamera()"),
    js60.indexOf("function focusAfterNavigation("),
  );

  function domElement(tagName, attrs = {}, rawStyle = "", rect = null) {
    const declared = new Map(Object.entries(styleOf(`style="${rawStyle}"`)));
    const attrMap = { ...attrs };
    if (rawStyle) attrMap.style = rawStyle;
    const node = {
      tagName: tagName.toUpperCase(),
      attrs: attrMap,
      children: [],
      childNodes: [],
      parentNode: null,
      parentElement: null,
      isConnected: true,
      declared,
      style: {
        getPropertyValue: (name) => declared.get(name) ?? "",
        setProperty: (name, value) => {
          declared.set(name, String(value));
          node.attrs.style = [...declared.entries()].map(([k, v]) => `${k}:${v}`).join(";") + ";";
        },
        removeProperty: (name) => {
          declared.delete(name);
          node.attrs.style = [...declared.entries()].map(([k, v]) => `${k}:${v}`).join(";");
        },
      },
      get attributes() {
        return Object.entries(node.attrs).map(([name, value]) => ({ name, value }));
      },
      get firstElementChild() {
        return node.children[0] || null;
      },
      get nextElementSibling() {
        if (!node.parentElement) return null;
        const siblings = node.parentElement.children;
        const idx = siblings.indexOf(node);
        return idx >= 0 && idx + 1 < siblings.length ? siblings[idx + 1] : null;
      },
      getAttribute(name) {
        return Object.prototype.hasOwnProperty.call(node.attrs, name) ? node.attrs[name] : null;
      },
      hasAttribute(name) {
        return Object.prototype.hasOwnProperty.call(node.attrs, name);
      },
      setAttribute(name, value) {
        const str = String(value);
        node.attrs[name] = str;
        if (name === "style") {
          declared.clear();
          for (const [k, v] of Object.entries(styleOf(`style="${str}"`))) {
            declared.set(k, v);
          }
        }
      },
      removeAttribute(name) {
        delete node.attrs[name];
        if (name === "style") declared.clear();
      },
      toggleAttribute(name, on) {
        const shouldSet = on === undefined ? !node.hasAttribute(name) : Boolean(on);
        if (shouldSet) node.attrs[name] = "";
        else delete node.attrs[name];
      },
      matches(sel) {
        return String(sel)
          .split(",")
          .map((s) => s.trim())
          .some((part) => {
            if (!part) return false;
            if (part === ".star") return (node.attrs.class || "").split(/\s+/).includes("star");
            if (part === ".sigil__name") return (node.attrs.class || "").split(/\s+/).includes("sigil__name");
            if (part === ".sigil__title") return (node.attrs.class || "").split(/\s+/).includes("sigil__title");
            if (part === "[data-cosmos]") return node.hasAttribute("data-cosmos");
            if (part === "[data-field]") return node.hasAttribute("data-field");
            if (part === "[data-constellation]") return node.hasAttribute("data-constellation");
            if (part === "[data-ui-notice]") return node.hasAttribute("data-ui-notice");
            if (part === ".star[data-orbit]") {
              return (node.attrs.class || "").split(/\s+/).includes("star") && node.hasAttribute("data-orbit");
            }
            if (part === "[data-agent-id]") return node.hasAttribute("data-agent-id");
            const attrMatch = part.match(/^\[([a-z0-9-]+)(?:="([^"]*)")?\]$/i);
            if (attrMatch) {
              if (!node.hasAttribute(attrMatch[1])) return false;
              return attrMatch[2] === undefined || node.getAttribute(attrMatch[1]) === attrMatch[2];
            }
            return false;
          });
      },
      closest: () => null,
      remove() {
        if (!node.parentElement) return;
        const siblings = node.parentElement.children;
        const idx = siblings.indexOf(node);
        if (idx >= 0) siblings.splice(idx, 1);
        node.parentElement.childNodes = [...siblings];
        node.parentElement = null;
        node.parentNode = null;
        node.isConnected = false;
      },
      insertBefore(child, ref) {
        if (child.parentElement) child.remove();
        const idx = ref ? node.children.indexOf(ref) : -1;
        if (idx >= 0) node.children.splice(idx, 0, child);
        else node.children.push(child);
        node.childNodes = [...node.children];
        child.parentElement = node;
        child.parentNode = node;
        child.isConnected = node.isConnected;
        return child;
      },
      replaceChildren(...nextChildren) {
        for (const existingChild of [...node.children]) {
          existingChild.parentElement = null;
          existingChild.parentNode = null;
          existingChild.isConnected = false;
        }
        node.children = [];
        for (const c of nextChildren) {
          if (c && typeof c === "object") node.insertBefore(c, null);
        }
        node.childNodes = [...node.children];
      },
      querySelector(sel) {
        return node.querySelectorAll(sel)[0] || null;
      },
      querySelectorAll(sel) {
        if (sel === "[data-constellation] .star") {
          const c = node.matches("[data-constellation]") ? node : node.querySelector("[data-constellation]");
          return c ? c.querySelectorAll(".star") : [];
        }
        const out = [];
        const visit = (cur) => {
          for (const ch of cur.children || []) {
            if (typeof ch.matches === "function" && ch.matches(sel)) out.push(ch);
            visit(ch);
          }
        };
        visit(node);
        return out;
      },
      addEventListener() {},
      prepend(child) {
        node.insertBefore(child, node.children[0] || null);
      },
      getBoundingClientRect: () =>
        rect || { left: 0, top: 0, width: 48, height: 18, right: 48, bottom: 18 },
    };
    return node;
  }

  function makeStarNode(agentId, styleStr, extraAttrs = {}) {
    const li = domElement("li", { class: "star", "data-agent-id": agentId, "data-in-view": "true", ...extraAttrs }, styleStr);
    const nameEl = domElement("span", { class: "sigil__name" }, "", { left: 0, top: 0, width: 64, height: 18, right: 64, bottom: 18 });
    const titleEl = domElement("p", { class: "sigil__title" }, "", { left: 0, top: 0, width: 96, height: 16, right: 96, bottom: 16 });
    li.replaceChildren(nameEl, titleEl);
    return li;
  }

  const morphRoot = domElement("main", {
    class: "cosmos",
    "data-cosmos": "",
    "data-crew-empty": "false",
    "data-view": "intimate",
    "data-view-id": "agent-1",
    "data-ui-cosmos-path": "/ui/cosmos",
  });
  const morphField = domElement(
    "section",
    {
      class: "field",
      "data-field": "",
      "data-three-module": field.getAttribute("data-three-module") || "",
      "data-orrery-elevation": field.getAttribute("data-orrery-elevation") || "38",
      "data-orrery-extent": field.getAttribute("data-orrery-extent") || "4.7",
      "data-orrery-scene": field.getAttribute("data-orrery-scene") || "",
    },
    attr(fieldTag, "style") || "",
    fieldBox,
  );
  const morphConst = domElement("ul", { class: "constellation", "data-constellation": "" }, "", starsBox);
  const initialIntimateStar = makeStarNode("agent-1", "--x:50.00;--y:50.00;--drift:0.100;--sigil-hue:140;");
  morphConst.replaceChildren(initialIntimateStar);
  morphField.replaceChildren(morphConst);
  morphRoot.replaceChildren(morphField);

  let morphFocused = true;
  let morphNow = 2000;
  let nextFetchedFresh = null;
  let scheduledRafs = [];

  const morphScope = {
    THREE,
    Math,
    Number,
    Boolean,
    Array,
    Map,
    Set,
    WeakMap,
    Object,
    String,
    JSON,
    URL,
    parseFloat,
    parseInt,
    Float32Array,
    Uint32Array,
    BigInt,
    performance: { now: () => morphNow },
    window: {
      devicePixelRatio: 1,
      location: { href: "https://krewos.localhost/?agent=agent-1", origin: "https://krewos.localhost", assign: () => {} },
      history: { pushState: () => {}, replaceState: () => {} },
    },
    document: {
      get hidden() {
        return false;
      },
      hasFocus: () => morphFocused,
      createElement: () => domElement("canvas"),
    },
    Element: class {},
    ResizeObserver: undefined,
    getComputedStyle: () => ({ getPropertyValue: (name) => (name === "--ink" ? "#e8ebf7" : "") }),
    cosmosRoot: () => morphRoot,
    cosmosData: (name) => morphRoot.getAttribute(name) || "",
    $: (sel, r) => (r || morphRoot).querySelector(sel),
    $$: (sel, r) => (r || morphRoot).querySelectorAll(sel),
    starOf: (id) => morphConst.querySelector(`[data-agent-id="${id}"]`),
    cssEscape: (v) => v,
    getHtml: async () => ({
      querySelector: (sel) => (sel === "[data-cosmos]" ? nextFetchedFresh : null),
    }),
    syncMeridianToolStations: () => {},
    syncActiveGenesisPreview: () => {},
    syncCirclesList: () => {},
    clearLitRings: () => {},
    wakeOrrery: () => {},
    pinStream: () => {},
    focusComposerMessage: () => {},
    orreryView: () => morphSky,
    requestAnimationFrame: (cb) => {
      scheduledRafs.push(cb);
      return scheduledRafs.length;
    },
    cancelAnimationFrame: () => {},
    setTimeout: () => 1,
    clearTimeout: () => {},
  };
  vm.createContext(morphScope);
  const fullClockSlice = js60.slice(
    js60.indexOf("/* ---- orrery: the script turns"),
    js60.indexOf("/** Lean the camera toward"),
  );
  vm.runInContext(
    `${copyAttrsFn}\n${morphSlice}\n${fullClockSlice}\n${navSlice}\n${js62}\nthis.api = { buildOrrery, morphConstellation, morphCosmos, placeOrbits, navigate, showRejection, setOrbitSeconds: (s) => { orbitSeconds = s; }, attachOrrery: (o) => { orrery = o; } };`,
    morphScope,
  );
  const morphSky = morphScope.api.buildOrrery(THREE, morphField);
  morphScope.api.attachOrrery(morphSky);
  const stepMorphFrames = (count, clock) => {
    for (let i = 0; i < count; i += 1) {
      morphNow += 16;
      const p = morphSky.paint(morphNow, clock);
      morphScope.api.placeOrbits(clock, morphSky, p);
    }
  };

  // 10a. Intimate DM view: settle on agent-1, then trigger `showRejection` while window is unfocused (`!document.hasFocus()`).
  // `.notice` stays in root, and `agent-1`'s `.star` MUST stay anchored at the 3D header (`--y < 15%`), NEVER stranded at `50.00%`.
  stepMorphFrames(120, 25);
  const settledIntimateY = parseFloat(initialIntimateStar.style.getPropertyValue("--y"));
  const settledIntimatePx = initialIntimateStar.style.getPropertyValue("--star-px");
  if (!(settledIntimateY > 2 && settledIntimateY < 15) || !settledIntimatePx) {
    fail(`morph-intimate setup: expected header --y in (2, 15) and --star-px set, got --y=${settledIntimateY}, --star-px=${settledIntimatePx}`);
  }

  const freshRejectedCosmos = domElement("main", {
    class: "cosmos",
    "data-cosmos": "",
    "data-crew-empty": "false",
    "data-view": "intimate",
    "data-view-id": "agent-1",
    "data-ui-cosmos-path": "/ui/cosmos",
  });
  const freshNotice = domElement("p", { class: "notice", role: "alert", "data-ui-notice": "missing-byok" });
  const freshRejField = domElement(
    "section",
    {
      class: "field",
      "data-field": "",
      "data-three-module": morphField.getAttribute("data-three-module") || "",
      "data-orrery-elevation": morphField.getAttribute("data-orrery-elevation") || "38",
      "data-orrery-extent": morphField.getAttribute("data-orrery-extent") || "4.7",
      "data-orrery-scene": morphField.getAttribute("data-orrery-scene") || "",
    },
    attr(fieldTag, "style") || "",
  );
  const freshRejConst = domElement("ul", { class: "constellation", "data-constellation": "" });
  freshRejConst.replaceChildren(
    makeStarNode("agent-1", "--x:50.00;--y:50.00;--drift:0.100;--sigil-hue:140;"),
  );
  freshRejField.replaceChildren(freshRejConst);
  freshRejectedCosmos.replaceChildren(freshNotice, freshRejField);

  nextFetchedFresh = freshRejectedCosmos;
  morphFocused = false; // Even when unfocused (0 FPS rAF halt), synchronous projection must keep the label anchored!
  morphScope.api.setOrbitSeconds(25);
  await morphScope.api.showRejection("/?agent=agent-1&error=missing-byok");

  if (!morphRoot.querySelector("[data-ui-notice]")) {
    fail("morph-intimate: expected showRejection to mount [data-ui-notice] in cosmos root");
  }
  const afterRejectY = parseFloat(initialIntimateStar.style.getPropertyValue("--y"));
  const afterRejectPx = initialIntimateStar.style.getPropertyValue("--star-px");
  if (Math.abs(afterRejectY - settledIntimateY) > 0.25 || !afterRejectPx) {
    fail(
      `morph-intimate bug: after error notice, agent-1 label detached to --y=${afterRejectY} / --star-px="${afterRejectPx}" instead of staying anchored at header --y=${settledIntimateY}`,
    );
  }
  // Even when focused and subsequent placeOrbits runs, it must remain at header --y.
  morphFocused = true;
  morphScope.api.placeOrbits(25, morphSky, true);
  const afterNextTickY = parseFloat(initialIntimateStar.style.getPropertyValue("--y"));
  if (Math.abs(afterNextTickY - settledIntimateY) > 0.25) {
    fail(`morph-intimate cache bug: subsequent placeOrbits left agent-1 at --y=${afterNextTickY} instead of ${settledIntimateY}`);
  }

  // 10b. Circle view: settle council members (`agent-1`, `agent-2`, `agent-3`), then morph with SSR `row_positions` (`--y:50.00`).
  morphRoot.setAttribute("data-view", "circle");
  morphRoot.setAttribute("data-view-id", "c1");
  morphConst.replaceChildren(
    makeStarNode("agent-1", "--x:8.00;--y:50.00;--sigil-hue:140;"),
    makeStarNode("agent-2", "--x:50.00;--y:50.00;--sigil-hue:200;"),
    makeStarNode("agent-3", "--x:92.00;--y:50.00;--sigil-hue:260;"),
  );
  stepMorphFrames(120, 30);
  const settledCircleCoords = morphConst.children.map((s) => ({
    id: s.getAttribute("data-agent-id"),
    x: parseFloat(s.style.getPropertyValue("--x")),
    y: parseFloat(s.style.getPropertyValue("--y")),
  }));
  if (settledCircleCoords.some((c) => !(c.y > 2 && c.y < 16))) {
    fail(`morph-circle setup: expected council header --y in (2, 16), got ${JSON.stringify(settledCircleCoords)}`);
  }
  const freshCircleConst = domElement("ul", { class: "constellation", "data-constellation": "" });
  freshCircleConst.replaceChildren(
    makeStarNode("agent-1", "--x:8.00;--y:50.00;--sigil-hue:140;"),
    makeStarNode("agent-2", "--x:50.00;--y:50.00;--sigil-hue:200;"),
    makeStarNode("agent-3", "--x:92.00;--y:50.00;--sigil-hue:260;"),
  );
  morphScope.api.morphConstellation(morphConst, freshCircleConst);
  morphScope.api.placeOrbits(30, morphSky, true);
  for (const expected of settledCircleCoords) {
    const starEl = morphScope.starOf(expected.id);
    const gotX = parseFloat(starEl.style.getPropertyValue("--x"));
    const gotY = parseFloat(starEl.style.getPropertyValue("--y"));
    if (Math.abs(gotX - expected.x) > 0.25 || Math.abs(gotY - expected.y) > 0.25) {
      fail(
        `morph-circle bug: member ${expected.id} detached to (${gotX}, ${gotY}) after constellation morph instead of council header (${expected.x}, ${expected.y})`,
      );
    }
  }

  // 10c. Field view while paused/held at clock=75s: morphing with SSR `t=0` stars must immediately re-project to clock=75s.
  morphRoot.setAttribute("data-view", "field");
  morphRoot.setAttribute("data-view-id", "");
  const buildFieldDomStars = () =>
    [...html.matchAll(/<li[^>]*class="star"[^>]*>/g)].map((m) =>
      makeStarNode(
        attr(m[0], "data-agent-id"),
        attr(m[0], "style") || "",
        Object.fromEntries(
          ["data-orbit", "data-sun", "data-ring", "data-rings"]
            .filter((n) => m[0].includes(`${n}=`) || m[0].includes(`${n} `))
            .map((n) => [n, attr(m[0], n) ?? ""]),
        ),
      ),
    );
  morphConst.replaceChildren(...buildFieldDomStars());
  stepMorphFrames(120, 75);
  const orbiter1At75 = {
    x: parseFloat(morphScope.starOf("agent-1").style.getPropertyValue("--x")),
    y: parseFloat(morphScope.starOf("agent-1").style.getPropertyValue("--y")),
  };
  const freshFieldConst = domElement("ul", { class: "constellation", "data-constellation": "" });
  freshFieldConst.replaceChildren(...buildFieldDomStars());
  morphScope.api.morphConstellation(morphConst, freshFieldConst);
  morphScope.api.placeOrbits(75, morphSky, true);
  const afterFieldMorph = {
    x: parseFloat(morphScope.starOf("agent-1").style.getPropertyValue("--x")),
    y: parseFloat(morphScope.starOf("agent-1").style.getPropertyValue("--y")),
  };
  if (
    Math.abs(afterFieldMorph.x - orbiter1At75.x) > 0.25 ||
    Math.abs(afterFieldMorph.y - orbiter1At75.y) > 0.25
  ) {
    fail(
      `morph-field bug: held orbiter agent-1 snapped to (${afterFieldMorph.x}, ${afterFieldMorph.y}) instead of staying at t=75s (${orbiter1At75.x}, ${orbiter1At75.y})`,
    );
  }

  // 10d. Behind-camera guard (`scratch.z > 1` in NDC): a world point behind the camera lens must never
  // invert signs onto random mid-screen coordinates; `placeOrbits` marks `.star[data-behind-camera]`.
  const camNow = morphSky.cameraState();
  const behindWorld = {
    x: camNow.position.x + (camNow.position.x - camNow.target.x),
    y: camNow.position.y + (camNow.position.y - camNow.target.y),
    z: camNow.position.z + (camNow.position.z - camNow.target.z),
  };
  const behindSeen = morphSky.project(behindWorld, 0.72);
  if (!behindSeen || behindSeen.behind !== true) {
    fail(`behind-camera bug: expected sky.project() on point behind camera to flag behind=true, got ${JSON.stringify(behindSeen)}`);
  }
}

// 11. Async shader precompilation & Eclipse & Horizon loader lifecycle
{
  // 11a. Populated cosmos scene dispatches all 13 distinct GLSL shader programs in parallel (KHR_parallel_shader_compile),
  //      warms PSOs on the default "srgb" framebuffer in a 1x1 scissor/viewport with 0 cache misses,
  //      and yields 0 requestAnimationFrame ticks when compileAsync is warm (< 12ms).
  compiledPrograms.clear();
  compiledColorSpacePrograms.clear();
  warmOffscreenTargetDraws = 0;
  warmDefaultFramebufferDraws = 0;
  warmCacheMisses = 0;
  clearCalls = 0;
  inFlightCompiles = 0;
  maxConcurrentCompiles = 0;
  const cosmosProgress = [];
  // Stub rAF so any nextOrreryFrame() inside warmShaders would hang and fail the test immediately.
  scope.requestAnimationFrame = () => 1;
  try {
    await sky.warmShaders((pct, label) => cosmosProgress.push({ pct, label }));
  } finally {
    delete scope.requestAnimationFrame;
  }
  if (compiledPrograms.size !== 13) {
    fail(`warmShaders (cosmos): expected 13 distinct GLSL shader programs compiled, got ${compiledPrograms.size}`);
  }
  if (compiledColorSpacePrograms.size !== 14) {
    fail(`warmShaders (cosmos): expected 14 (shader, colorSpace) variants (13 srgb + 1 skyCache srgb-linear), got ${compiledColorSpacePrograms.size}`);
  }
  if (maxConcurrentCompiles < 13) {
    fail(`warmShaders (cosmos): expected all 13 shaders dispatched in parallel (maxConcurrentCompiles >= 13), got ${maxConcurrentCompiles}`);
  }
  if (warmDefaultFramebufferDraws < 13 || warmOffscreenTargetDraws !== 0) {
    fail(`warmShaders (cosmos): expected >= 13 default-framebuffer 1x1 PSO warmup draws and 0 offscreen WebGLRenderTarget draws, got default=${warmDefaultFramebufferDraws}, offscreen=${warmOffscreenTargetDraws}`);
  }
  if (warmCacheMisses !== 0) {
    fail(`warmShaders (cosmos): warmDrawOne triggered ${warmCacheMisses} synchronous colorSpace cache-miss recompilations`);
  }
  if (activeScissorTest !== false || clearCalls < 1) {
    fail(`warmShaders (cosmos): expected scissorTest=false and clear() after warmDraws, got scissorTest=${activeScissorTest}, clearCalls=${clearCalls}`);
  }
  if (cosmosProgress.length < 5) {
    fail(`warmShaders (cosmos): expected multi-stage progress reports, got ${cosmosProgress.length}`);
  }
  for (let i = 1; i < cosmosProgress.length; i += 1) {
    if (cosmosProgress[i].pct < cosmosProgress[i - 1].pct) {
      fail(`warmShaders (cosmos): progress went backward at ${i}: ${JSON.stringify(cosmosProgress)}`);
    }
    if (!cosmosProgress[i].label) {
      fail(`warmShaders (cosmos): missing stage label at ${i}`);
    }
  }
  if (cosmosProgress[cosmosProgress.length - 1].pct < 95) {
    fail(`warmShaders (cosmos): expected final shader warmup progress >= 95, got ${cosmosProgress[cosmosProgress.length - 1].pct}`);
  }

  // 11a1. Single-context WebGL2 acquisition without a throwaway probe context (never calls WEBGL_lose_context).
  let probeCalls = 0;
  let lastCtxAttrs = null;
  let loseContextCalled = false;
  const mockCanvas = {
    getContext(kind, attrs) {
      probeCalls += 1;
      if (kind !== "webgl2") return null;
      lastCtxAttrs = attrs;
      return {
        getExtension() {
          loseContextCalled = true;
          return { loseContext() { loseContextCalled = true; } };
        },
      };
    },
  };
  const acquiredGl = acquireWebGL2Context(mockCanvas);
  if (!acquiredGl || probeCalls !== 1 || loseContextCalled || lastCtxAttrs?.antialias !== false || lastCtxAttrs?.stencil !== false || lastCtxAttrs?.alpha !== true) {
    fail(`acquireWebGL2Context bug: expected single webgl2 context without loseContext, got calls=${probeCalls} lose=${loseContextCalled} attrs=${JSON.stringify(lastCtxAttrs)}`);
  }

  // 11a2. Super-ultrawide 5120x1440 @ 1.5x DPR must cap WebGL render pixel budget (never 16.6 MP)
  //       and must NOT re-render skyCacheTarget every frame during intro ramp when camera is static.
  const prevDpr = scope.window.devicePixelRatio;
  scope.window.devicePixelRatio = 1.5;
  const ultrawideBox = { left: 0, top: 0, width: 5120, height: 1440, right: 5120, bottom: 1440 };
  const ultrawideField = element(
    {
      "data-three-module": "/vendor/three/three.module.js",
      "data-orrery-elevation": "24.00",
      "data-orrery-extent": "5.4000",
      "data-orrery-scene": field.getAttribute("data-orrery-scene"),
    },
    {},
    ultrawideBox,
  );
  const ultrawideSky = buildOrrery(THREE, ultrawideField);
  ultrawideSky.paint(100, 0);
  const renderedPixels = Math.round(lastRenderWidth * lastPixelRatio) * Math.round(lastRenderHeight * lastPixelRatio);
  if (renderedPixels > 4500000) {
    fail(`ultrawide pixel budget bug: 5120x1440 @ 1.5x DPR allocated ${renderedPixels} pixels (${lastRenderWidth}x${lastRenderHeight} @ dpr ${lastPixelRatio}), expected <= 4.5M`);
  }
  // Advance 5 frames (100ms total < 300ms sky twinkle window) during intro on static camera:
  // skyCacheTarget must NOT re-render on every intro frame.
  skyCacheRenders = 0;
  for (let i = 1; i <= 5; i += 1) {
    ultrawideSky.paint(100 + i * 16, 0);
  }
  if (skyCacheRenders > 1) {
    fail(`skyCache intro thrash bug: expected <= 1 skyCache render during 80ms intro window, got ${skyCacheRenders}`);
  }
  scope.window.devicePixelRatio = prevDpr;

  // 11b. Minimal /login scene (0 rings, 0 orbiters, 1 sun) STILL pre-compiles all 13 GLSL shader programs
  //      with 0 offscreen warm draws and 0 cache misses.
  compiledPrograms.clear();
  compiledColorSpacePrograms.clear();
  warmOffscreenTargetDraws = 0;
  warmDefaultFramebufferDraws = 0;
  warmCacheMisses = 0;
  const loginField = element(
    {
      "data-three-module": "/vendor/three/three.module.js",
      "data-orrery-elevation": "24.00",
      "data-orrery-extent": "5.4000",
      "data-orrery-scene": JSON.stringify({
        rings: [],
        agents: [
          {
            id: "helios",
            name: "KrewOS",
            title: "",
            href: "/login",
            rank: "sun",
            body: "star",
            seed: "krewos-pole",
            hue: 180,
            energy: 0.5,
            warmth: 0.5,
            rigor: 0.5,
            state: "idle",
            diameter: 1.4,
            hoop: false,
            drift: 0,
            orbit: null,
          },
        ],
        circles: [],
        whispers: [],
      }),
    },
    {},
    fieldBox,
  );
  const loginSky = buildOrrery(THREE, loginField);
  await loginSky.warmShaders(() => {});
  if (compiledPrograms.size !== 13) {
    fail(`warmShaders (/login minimal): expected all 13 GLSL shader programs precompiled, got ${compiledPrograms.size}`);
  }
  if (warmOffscreenTargetDraws !== 0 || warmCacheMisses !== 0) {
    fail(`warmShaders (/login minimal): expected 0 offscreen draws and 0 cache misses, got offscreen=${warmOffscreenTargetDraws}, misses=${warmCacheMisses}`);
  }

  // 11c. Loader controller anti-flash warm-cache path (< 280ms) and cold-load lifecycle (>= 280ms).
  let fakeNow = 0;
  let nextTimerId = 1;
  const pendingTimers = new Map();
  const fakeSetTimeout = (fn, ms) => {
    const id = nextTimerId++;
    pendingTimers.set(id, { fn, at: fakeNow + ms });
    return id;
  };
  const fakeClearTimeout = (id) => {
    pendingTimers.delete(id);
  };
  const advanceTimers = (deltaMs) => {
    const target = fakeNow + deltaMs;
    while (true) {
      let earliestId = null;
      let earliestAt = Infinity;
      for (const [id, entry] of pendingTimers.entries()) {
        if (entry.at <= target && entry.at < earliestAt) {
          earliestAt = entry.at;
          earliestId = id;
        }
      }
      if (earliestId === null) break;
      const { fn } = pendingTimers.get(earliestId);
      pendingTimers.delete(earliestId);
      fakeNow = earliestAt;
      fn();
    }
    fakeNow = target;
  };

  const makeLoaderDom = () => {
    let removed = false;
    const barEl = element({ "aria-valuenow": "0" }, {});
    const labelEl = { textContent: "Initializing observatory…" };
    const pctEl = { textContent: "0%" };
    const rootEl = element({ "data-state": "veil" }, {});
    rootEl.remove = () => {
      removed = true;
    };
    return { rootEl, barEl, labelEl, pctEl, isRemoved: () => removed };
  };

  const loaderScope = {
    Math,
    Number,
    Date,
    setTimeout: fakeSetTimeout,
    clearTimeout: fakeClearTimeout,
    $: (sel, rootEl) => {
      if (!rootEl || !rootEl._children) return null;
      return rootEl._children[sel] || null;
    },
  };
  vm.createContext(loaderScope);
  const loaderSrc = js62.slice(
    js62.indexOf("function orreryNowMs()"),
    js62.indexOf("function ensureOrreryLoader()"),
  );
  vm.runInContext(`${loaderSrc}\nthis.createOrreryLoaderController = createOrreryLoaderController;`, loaderScope);

  // Warm-cache fast path: finish at t=200ms (< 280ms) -> fast-exit without revealing stage.
  const warm = makeLoaderDom();
  warm.rootEl._children = {
    "[data-orrery-loader-bar]": warm.barEl,
    "[data-orrery-loader-label]": warm.labelEl,
    "[data-orrery-loader-pct]": warm.pctEl,
  };
  const warmCtrl = loaderScope.createOrreryLoaderController(warm.rootEl, () => fakeNow);
  advanceTimers(200);
  warmCtrl.update(90, "Tuning resonance arcs…");
  if (warmCtrl.isStageVisible() !== false) {
    fail("warm-cache loader bug: isStageVisible() must remain false inside 280ms grace window");
  }
  warmCtrl.finish(false);
  if (warm.rootEl.getAttribute("data-stage") === "visible") {
    fail("warm-cache loader bug: stage must not become visible when compile finishes in < 280ms");
  }
  if (warm.rootEl.getAttribute("data-state") !== "fast-exit") {
    fail(`warm-cache loader bug: expected data-state="fast-exit", got ${warm.rootEl.getAttribute("data-state")}`);
  }
  advanceTimers(300);
  if (!warm.isRemoved()) {
    fail("warm-cache loader bug: loader DOM node must be removed after fast-exit dissolve");
  }

  // Cold-load path: stage reveals at 280ms, progress updates monotonically, dwells >= 400ms, pulses complete, then exits.
  fakeNow = 0;
  pendingTimers.clear();
  const cold = makeLoaderDom();
  cold.rootEl._children = {
    "[data-orrery-loader-bar]": cold.barEl,
    "[data-orrery-loader-label]": cold.labelEl,
    "[data-orrery-loader-pct]": cold.pctEl,
  };
  const coldCtrl = loaderScope.createOrreryLoaderController(cold.rootEl, () => fakeNow);
  advanceTimers(290);
  if (cold.rootEl.getAttribute("data-stage") !== "visible" || coldCtrl.isStageVisible() !== true) {
    fail("cold-load loader bug: expected data-stage=\"visible\" after 280ms grace window");
  }
  coldCtrl.update(72, "Forging celestial bodies…");
  if (cold.barEl.getAttribute("aria-valuenow") !== "72" || cold.pctEl.textContent !== "72%") {
    fail(`cold-load loader bug: expected 72% telemetry, got aria=${cold.barEl.getAttribute("aria-valuenow")} pct=${cold.pctEl.textContent}`);
  }
  if (cold.labelEl.textContent !== "Forging celestial bodies…") {
    fail(`cold-load loader bug: expected stage label, got ${cold.labelEl.textContent}`);
  }
  // Finish at t=390ms (only 110ms after reveal -> must dwell 290ms to meet 400ms minimum dwell).
  advanceTimers(100);
  coldCtrl.finish(false);
  if (cold.rootEl.getAttribute("data-state") !== "veil") {
    fail(`cold-load loader bug: expected dwell before complete pulse, got ${cold.rootEl.getAttribute("data-state")}`);
  }
  advanceTimers(300);
  if (cold.rootEl.getAttribute("data-state") !== "complete") {
    fail(`cold-load loader bug: expected data-state="complete" luminous pulse, got ${cold.rootEl.getAttribute("data-state")}`);
  }
  advanceTimers(150);
  if (cold.rootEl.getAttribute("data-state") !== "exiting") {
    fail(`cold-load loader bug: expected data-state="exiting" after pulse, got ${cold.rootEl.getAttribute("data-state")}`);
  }
  advanceTimers(600);
  if (!cold.isRemoved()) {
    fail("cold-load loader bug: loader DOM node must be removed after celestial exit");
  }

  // Unsupported WebGL2 path: fail() keeps veil visible with alert role and error message (no 2D fallback).
  fakeNow = 0;
  pendingTimers.clear();
  const unsup = makeLoaderDom();
  unsup.rootEl._children = {
    "[data-orrery-loader-bar]": unsup.barEl,
    "[data-orrery-loader-label]": unsup.labelEl,
    "[data-orrery-loader-pct]": unsup.pctEl,
  };
  const unsupCtrl = loaderScope.createOrreryLoaderController(unsup.rootEl, () => fakeNow);
  unsupCtrl.fail("WebGL2 is required to run KrewOS.");
  advanceTimers(60000);
  if (
    unsup.isRemoved() ||
    unsup.rootEl.getAttribute("data-stage") !== "visible" ||
    unsup.rootEl.getAttribute("data-state") !== "unsupported" ||
    unsup.rootEl.getAttribute("role") !== "alert" ||
    unsup.labelEl.textContent !== "WebGL2 is required to run KrewOS."
  ) {
    fail(
      `unsupported WebGL2 loader bug: expected persistent unsupported alert veil, got removed=${unsup.isRemoved()} state=${unsup.rootEl.getAttribute("data-state")} role=${unsup.rootEl.getAttribute("role")} label=${unsup.labelEl.textContent}`,
    );
  }
  if (placeOrbits(10, null) !== false) {
    fail("placeOrbits(clock, null) must return false with no 2D flatSighting fallback");
  }
}

/* Inset Panel 3D Observatory Window scissor-clipping contract for Agent & Circle editors */
{
  const savedView = currentView;
  const savedViewId = currentViewId;
  currentView = "field";
  currentViewId = "";

  const agentViewportRect = {
    left: 820,
    top: 88,
    width: 700,
    height: 190,
    right: 1520,
    bottom: 278,
  };
  genesisDialogMock = {
    open: true,
    matches: (sel) => sel === ":modal",
  };
  genesisViewportMock = element({}, {}, agentViewportRect);
  sky.previewGenesis({
    mode: "create",
    rank: "orbiter",
    seed: "genesis",
    morphSeed: "genesis",
    hue: 180,
    energy: 0.5,
    warmth: 0.5,
    rigor: 0.5,
  });
  frame(200);
  if (!lastMainRenderState || !lastMainRenderState.scissorTest) {
    fail("Genesis Inset Panel preview must enable WebGL scissor-clipping inside [data-genesis-viewport]");
  }
  const expectedAgentX = agentViewportRect.left - fieldBox.left;
  const expectedAgentY = fieldBox.height - (agentViewportRect.top - fieldBox.top + agentViewportRect.height);
  if (
    !lastMainRenderState.scissor ||
    Math.abs(lastMainRenderState.scissor.x - expectedAgentX) > 1 ||
    Math.abs(lastMainRenderState.scissor.y - expectedAgentY) > 1 ||
    Math.abs(lastMainRenderState.scissor.w - agentViewportRect.width) > 1 ||
    Math.abs(lastMainRenderState.scissor.h - agentViewportRect.height) > 1
  ) {
    fail(
      `Genesis viewport scissor mismatch: got ${JSON.stringify(lastMainRenderState.scissor)}, expected (${expectedAgentX}, ${expectedAgentY}, ${agentViewportRect.width}, ${agentViewportRect.height})`,
    );
  }
  if (activeScissorTest !== false) {
    fail("WebGL scissor test must be disabled after rendering the preview viewport");
  }
  if (!(lastMainCameraDistance > 1.2 && lastMainCameraDistance < 2.25)) {
    fail(
      `Genesis orbiter preview camera must frame the planet generously (distance in 1.2..2.25), got ${lastMainCameraDistance}`,
    );
  }

  genesisDialogMock = null;
  genesisViewportMock = null;
  sky.previewGenesis(null);
  frame(201);
  if (lastMainRenderState && lastMainRenderState.scissorTest) {
    fail("Closing Genesis preview must restore full-canvas rendering with scissorTest=false");
  }

  const circleViewportRect = {
    left: 280,
    top: 92,
    width: 460,
    height: 168,
    right: 740,
    bottom: 260,
  };
  circleRitualMock = { open: true };
  circleViewportMock = element({}, {}, circleViewportRect);
  sky.previewCouncil(["agent-0", "agent-1"]);
  frame(202);
  if (!lastMainRenderState || !lastMainRenderState.scissorTest) {
    fail("Circle Inset Panel preview must enable WebGL scissor-clipping inside [data-circle-viewport]");
  }
  const expectedCircleX = circleViewportRect.left - fieldBox.left;
  const expectedCircleY = fieldBox.height - (circleViewportRect.top - fieldBox.top + circleViewportRect.height);
  if (
    !lastMainRenderState.scissor ||
    Math.abs(lastMainRenderState.scissor.x - expectedCircleX) > 1 ||
    Math.abs(lastMainRenderState.scissor.y - expectedCircleY) > 1 ||
    Math.abs(lastMainRenderState.scissor.w - circleViewportRect.width) > 1 ||
    Math.abs(lastMainRenderState.scissor.h - circleViewportRect.height) > 1
  ) {
    fail(
      `Circle viewport scissor mismatch: got ${JSON.stringify(lastMainRenderState.scissor)}, expected (${expectedCircleX}, ${expectedCircleY}, ${circleViewportRect.width}, ${circleViewportRect.height})`,
    );
  }
  circleRitualMock = null;
  circleViewportMock = null;
  sky.previewCouncil(null);
  currentView = savedView;
  currentViewId = savedViewId;
  frame(203);
}

console.log("orrery harness ok");



