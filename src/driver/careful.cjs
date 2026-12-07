'use strict';
/*
 * Motor planning adapted from CloakBrowser 0.6.5 human/mouse.py,
 * human/keyboard.py, human/engine.py and the careful preset in human/config.py. The private driver retains actionability,
 * frame routing, native events and cancellation. No page script is installed.
 */
// Driver dispatch catches ordinary exceptions. Programmer invariants must stop
// the child instead of becoming recoverable protocol errors.
function invariant(condition) { if (!condition) process.abort(); }
const FRAME_MS = 1000 / 60;
const STEPS = 400;
const random = (low, high) => low + Math.random() * (high - low);
function lognormal(median, spread) {
  const normal = Math.sqrt(-2 * Math.log(Math.max(Number.MIN_VALUE, Math.random()))) *
    Math.cos(2 * Math.PI * Math.random());
  return median * Math.exp(normal * spread);
}
function state() {
  return { points: new Float64Array(STEPS * 3), count: 0, initialized: false };
}
function stroke(plan, sx, sy, ex, ey, duration) {
  invariant(plan.points.length === STEPS * 3);
  invariant(plan.count <= 200);
  const distance = Math.hypot(ex - sx, ey - sy);
  if (distance < 0.5) return;
  const total = duration ?? Math.max(FRAME_MS * 2, lognormal(220 + 95 * Math.log2(1 + distance / 8), 0.3));
  const steps = Math.max(2, Math.min(200, Math.round(total / FRAME_MS)));
  const dx = ex - sx, dy = ey - sy, ux = dx / distance, uy = dy / distance;
  const bias1 = random(-0.12, 0.12) * distance;
  const bias2 = Math.random() < 0.8 ? bias1 * random(0.2, 1.2) : random(-0.12, 0.12) * distance;
  const c1x = sx + dx * 0.25 - uy * bias1, c1y = sy + dy * 0.25 + ux * bias1;
  const c2x = sx + dx * 0.75 - uy * bias2, c2y = sy + dy * 0.75 + ux * bias2;
  const exponent = Math.log(0.5) / Math.log(random(0.22, 0.38));
  const amplitude = Math.min(1.5, distance * 0.02) * random(-1, 1);
  const waves = random(0.5, 1.5), phase = random(0, Math.PI);
  const beginning = plan.count;
  let lastX = sx, lastY = sy, previous = 0;
  for (let step = 1; step <= steps; ++step) {
    const time = Math.min(1, (step + (step < steps ? random(-0.2, 0.2) : 0)) / steps);
    let x = ex, y = ey;
    if (step === steps) {
      if (Math.abs(x - lastX) < 1 && Math.abs(y - lastY) < 1) {
        if (plan.count === beginning) break;
        const offset = (plan.count - 1) * 3;
        plan.points[offset] = x;
        plan.points[offset + 1] = y;
        plan.points[offset + 2] += (time - previous) * total;
        break;
      }
    } else {
      const warped = time ** exponent;
      const t = warped ** 3 * (10 - 15 * warped + 6 * warped * warped), u = 1 - t;
      const drift = amplitude * Math.sin(Math.PI * time) * Math.sin(phase + 2 * Math.PI * waves * time);
      x = Math.round(u ** 3 * sx + 3 * u * u * t * c1x + 3 * u * t * t * c2x + t ** 3 * ex - uy * drift);
      y = Math.round(u ** 3 * sy + 3 * u * u * t * c1y + 3 * u * t * t * c2y + t ** 3 * ey + ux * drift);
      if (Math.abs(x - lastX) < 1 && Math.abs(y - lastY) < 1) continue;
    }
    invariant(plan.count < STEPS);
    const offset = plan.count++ * 3;
    plan.points[offset] = x;
    plan.points[offset + 1] = y;
    plan.points[offset + 2] = (time - previous) * total;
    previous = time;
    lastX = x;
    lastY = y;
  }
  invariant(plan.count <= STEPS);
}
async function move(mouse, progress, x, y, options) {
  if (!Number.isFinite(x) || !Number.isFinite(y)) throw new Error('Invalid pointer coordinates');
  const plan = mouse._stealthishPointer;
  if (!plan.initialized) {
    mouse._x = Math.round(random(400, 700));
    mouse._y = Math.round(random(45, 60));
    await mouse._raw.move(progress, mouse._x, mouse._y, mouse._lastButton, mouse._buttons,
      mouse._keyboard._modifiers(), false);
    plan.initialized = true;
  }
  plan.count = 0;
  const distance = Math.hypot(x - mouse._x, y - mouse._y);
  if (distance > 40 && Math.random() < 0.45) {
    const angle = Math.atan2(y - mouse._y, x - mouse._x) + random(-0.25, 0.25);
    let miss = distance * random(0.01, 0.05) + random(2, 5);
    if (Math.random() < 0.3) miss = -miss;
    const mx = Math.round(x + Math.cos(angle) * miss), my = Math.round(y + Math.sin(angle) * miss);
    stroke(plan, mouse._x, mouse._y, mx, my);
    const tail = plan.count;
    stroke(plan, mx, my, x, y, Math.max(FRAME_MS * 2,
      lognormal(90 + 25 * Math.log2(1 + Math.hypot(x - mx, y - my)), 0.3)));
    if (plan.count > tail) plan.points[tail * 3 + 2] += random(40, 140);
  } else {
    stroke(plan, mouse._x, mouse._y, x, y);
  }
  let scheduled = performance.now();
  for (let step = 0; step < plan.count; ++step) {
    const offset = step * 3;
    scheduled += plan.points[offset + 2];
    const delay = scheduled - performance.now();
    if (delay > 0) await progress.wait(delay);
    // Record a dispatched position before waiting for its acknowledgement.
    mouse._x = plan.points[offset];
    mouse._y = plan.points[offset + 1];
    await mouse._raw.move(progress, mouse._x, mouse._y, mouse._lastButton, mouse._buttons,
      mouse._keyboard._modifiers(), !!options.forClick);
  }
}
async function click(mouse, progress, x, y, options) {
  const count = options.clickCount ?? 1;
  if (!Number.isInteger(count) || count < 1 || count > 3) throw new Error('Invalid click count');
  await mouse.move(progress, x, y, { forClick: true, steps: options.steps });
  await progress.wait(random(120, 280));
  for (let index = 1; index <= count; ++index) {
    try {
      await mouse.down(progress, { ...options, clickCount: index });
      await progress.wait(options.delay ?? random(80, 200));
    } finally {
      await mouse.up(progress, { ...options, clickCount: index });
    }
    if (index < count) await progress.wait(options.delay ?? random(60, 140));
  }
}
function typingState() {
  const releases = new Array(8);
  for (let index = 0; index < releases.length; ++index) releases[index] = { active: false, key: '', physical: '', due: 0 };
  return { releases, shift: false, shiftDue: undefined };
}
function hold() {
  const low = 70, high = 190;
  return Math.min(high * 2, Math.max(low / 2,
    lognormal(Math.sqrt(low * high), (Math.log(high) - Math.log(low)) / (2 * 1.6449))));
}
function keyGap(previous, key) {
  const left = 'qwertasdfgzxcvb`12345~!@#$%';
  let factor = 1;
  if (previous === ' ') factor = 1.3;
  else if (key === ' ') factor = 0.9;
  else if (previous && previous.toLowerCase() === key.toLowerCase()) factor = 1.05;
  else if (previous && previous.charCodeAt(0) < 128 && key.charCodeAt(0) < 128)
    factor = left.includes(previous.toLowerCase()) === left.includes(key.toLowerCase()) ? 1.1 : 0.85;
  let gap = lognormal(210 * factor, Math.log1p(100 / 210));
  if (Math.random() < 0.25 * (previous === '' || previous === ' ' ? 1 : 0.1)) gap += random(500, 1200);
  return Math.max(15, gap);
}
async function flush(keyboard, progress, until) {
  const state = keyboard._stealthishTyping;
  invariant(state.releases.length === 8);
  for (let count = 0; count <= state.releases.length; ++count) {
    let earliest = -1, due = until + 1;
    for (let index = 0; index < state.releases.length; ++index) {
      const release = state.releases[index];
      if (release.active && release.due <= until && (earliest < 0 || release.due < due)) {
        earliest = index; due = release.due;
      }
    }
    if (state.shiftDue !== undefined && state.shiftDue <= until && (earliest < 0 || state.shiftDue < due)) {
      const delay = state.shiftDue - performance.now();
      if (delay > 0) await progress.wait(delay);
      state.shiftDue = undefined;
      state.shift = false;
      await keyboard.up(progress, 'Shift');
    } else if (earliest >= 0) {
      const release = state.releases[earliest];
      const delay = release.due - performance.now();
      if (delay > 0) await progress.wait(delay);
      // Keep the slot active until key-up is acknowledged, so cleanup can retry
      // a release without ever replaying a key-down or text insertion.
      await keyboard.up(progress, !state.shift && /^[A-Z]$/.test(release.key) ? release.key.toLowerCase() : release.key);
      release.active = false;
    } else return;
  }
  invariant(!state.releases.some(release => release.active && release.due <= until));
  invariant(state.shiftDue === undefined || state.shiftDue > until);
}
async function type(keyboard, progress, text, options) {
  if (text.length > 65536) throw new Error('Input text limit');
  const state = keyboard._stealthishTyping;
  invariant(state.releases.length === 8);
  invariant(!state.shift && state.releases.every(release => !release.active));
  let previous = '', lastPress;
  try {
    for (const key of text) {
      let at = lastPress === undefined ? performance.now() : lastPress + (options?.delay ?? keyGap(previous, key));
      const shifted = /^[A-Z@#!$%^&*()_+{}|:"<>?~]$/.test(key);
      const textOnly = key.codePointAt(0) > 127;
      const physical = textOnly ? '' : keyboard._keyDescriptionForString(key).code;
      for (const release of state.releases)
        if (release.active && release.physical === physical) at = Math.max(at, release.due + 5);
      if (shifted) {
        if (state.shiftDue !== undefined) {
          state.shiftDue = undefined;
          await flush(keyboard, progress, at);
        } else {
          const lead = Math.min(520, Math.max(40, lognormal(Math.sqrt(80 * 260), (Math.log(260) - Math.log(80)) / (2 * 1.6449))));
          await flush(keyboard, progress, at - lead);
          const delay = at - lead - performance.now();
          if (delay > 0) await progress.wait(delay);
          state.shift = true;
          await keyboard.down(progress, 'Shift');
          await flush(keyboard, progress, at);
        }
      } else {
        await flush(keyboard, progress, at);
        if (state.shiftDue !== undefined) {
          state.shiftDue = undefined;
          state.shift = false;
          await keyboard.up(progress, 'Shift');
        }
      }
      const delay = at - performance.now();
      if (delay > 0) await progress.wait(delay);
      lastPress = Math.max(at, performance.now());
      const heldMs = options?.delay === undefined ? hold() : Math.min(options.delay, hold());
      const due = lastPress + heldMs;
      if (textOnly) {
        await keyboard.insertText(progress, key);
      } else {
        const release = state.releases.find(item => !item.active);
        if (!release) throw new Error('Held key limit');
        // Dev17's cancellation repair: track key-up before dispatching key-down.
        release.active = true; release.key = key; release.physical = physical; release.due = due;
        await keyboard.down(progress, key);
      }
      if (shifted) {
        state.shiftDue = Math.max(lastPress + 10, due + random(-50, 40));
        if (!/^[A-Z]$/.test(key)) state.shiftDue = Math.max(state.shiftDue, due + 5);
      }
      previous = key;
    }
    await flush(keyboard, progress, Infinity);
  } finally {
    for (const release of state.releases) {
      if (release.active) {
        await keyboard.up(progress, !state.shift && /^[A-Z]$/.test(release.key) ? release.key.toLowerCase() : release.key).catch(() => {});
        release.active = false;
      }
    }
    if (state.shift) await keyboard.up(progress, 'Shift').catch(() => {});
    state.shift = false;
    state.shiftDue = undefined;
  }
}
async function wheel(mouse, progress, deltaX, deltaY) {
  if (!Number.isFinite(deltaX) || !Number.isFinite(deltaY) || Math.max(Math.abs(deltaX), Math.abs(deltaY)) > 100000)
    throw new Error('Wheel distance limit');
  const notch = process.platform === 'win32' ? 100 : 120;
  const steps = Math.ceil(Math.max(Math.abs(deltaX), Math.abs(deltaY)) / notch);
  if (steps === 0) return;
  invariant(steps <= 1000);
  const acceleration = Math.round(random(2, 3)), deceleration = Math.round(random(2, 3));
  let flick = Math.floor(random(2, 6));
  let sentX = 0, sentY = 0;
  await progress.wait(random(150, 400));
  for (let index = 0; index < steps; ++index) {
    // Use full notches, followed by the exact remaining distance. A diagonal
    // scroll retains its direction; never round a requested distance away.
    const fraction = Math.min(1, (index + 1) * notch / Math.max(Math.abs(deltaX), Math.abs(deltaY)));
    const x = index + 1 === steps ? deltaX : deltaX * fraction;
    const y = index + 1 === steps ? deltaY : deltaY * fraction;
    await mouse._raw.wheel(progress, mouse._x, mouse._y, mouse._buttons,
      mouse._keyboard._modifiers(), x - sentX, y - sentY);
    sentX = x; sentY = y;
    if (index + 1 === steps) break;
    if (--flick <= 0) {
      flick = Math.floor(random(2, 6));
      await progress.wait(random(250, 600) + random(40, 120));
    } else {
      await progress.wait(index < acceleration || index >= steps - deceleration ? random(250, 600) : random(100, 200));
    }
  }
  invariant(sentX === deltaX);
  invariant(sentY === deltaY);
}
module.exports = { state, move, click, typingState, type, hold, wheel };


