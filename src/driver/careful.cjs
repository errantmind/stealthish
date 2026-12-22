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
const TARGET_WAIT_MS = 5000;

// Locator resolution and element checks share one retry budget. Do not race
// or interrupt mouse travel, typing, key release or navigation after a click.
function checkTargetWait(progress, NonRecoverableDOMError) {
  const { method } = progress.metadata;
  if (method !== 'click' && method !== 'hover' && method !== 'press' &&
      method !== 'type' && method !== 'fill') return false;
  const now = performance.now();
  progress._stealthishTargetDeadline ??= now + TARGET_WAIT_MS;
  if (now >= progress._stealthishTargetDeadline) throw new NonRecoverableDOMError('TARGET_NOT_READY');
  return true;
}

const random = (low, high) => low + Math.random() * (high - low);
function lognormal(median, spread) {
  const normal = Math.sqrt(-2 * Math.log(Math.max(Number.MIN_VALUE, Math.random()))) *
    Math.cos(2 * Math.PI * Math.random());
  return median * Math.exp(normal * spread);
}
function state() {
  return { points: new Float64Array(STEPS * 3), count: 0, initialized: false,
    wheelRemaining: 0, wheelLast: 0, wheelX: 0, wheelY: 0 };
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
  let lastX = sx, lastY = sy, previous = 0, pending = 0, elapsed = 0, clock = 1;
  for (let step = 1; step <= steps; ++step) {
    const time = Math.min(1, (step + (step < steps ? random(-0.2, 0.2) : 0)) / steps);
    // Separate the motor clock from path sampling. Using one jittered time for
    // both cancels speed variation near the curve's middle. Correlate successive
    // rates, then normalize this stroke to its planned total duration below.
    clock = Math.max(0.5, Math.min(1.75, clock * 0.6 + lognormal(1, 0.3) * 0.4));
    const interval = (time - previous) * total * clock;
    pending += interval;
    elapsed += interval;
    previous = time;
    let x = ex, y = ey;
    if (step === steps) {
      if (Math.abs(x - lastX) < 1 && Math.abs(y - lastY) < 1) {
        if (plan.count === beginning) break;
        const offset = (plan.count - 1) * 3;
        plan.points[offset] = x;
        plan.points[offset + 1] = y;
        plan.points[offset + 2] += pending;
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
    plan.points[offset + 2] = pending;
    pending = 0;
    lastX = x;
    lastY = y;
  }
  invariant(plan.count <= STEPS);
  if (plan.count > beginning) {
    invariant(Number.isFinite(elapsed) && elapsed > 0);
    for (let index = beginning; index < plan.count; ++index) plan.points[index * 3 + 2] *= total / elapsed;
  }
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
  for (let step = 0; step < plan.count; ++step) {
    const offset = step * 3;
    // Preserve the reviewed per-event interval. If a dispatch is slow, do not
    // compress later events into a catch-up burst to reach a nominal end time.
    await progress.wait(plan.points[offset + 2]);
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
      await mouse.up(releaseProgress(progress), { ...options, clickCount: index });
    }
    if (index < count) await progress.wait(options.delay ?? random(60, 140));
  }
}
function typingState() {
  const releases = new Array(8);
  for (let index = 0; index < releases.length; ++index) releases[index] = { active: false, key: '', physical: '', due: 0 };
  const fieldSegments = new Array(12);
  for (let index = 0; index < fieldSegments.length; ++index) fieldSegments[index] = { kind: '', x: 0, y: 0 };
  return { releases, shift: false, shiftDue: undefined,
    shortcutKeys: new Array(8).fill(''), shortcutBusy: false,
    fieldNodes: new Array(256), fieldSegments, fieldBusy: false };
}
function hold() {
  const low = 70, high = 190;
  return Math.min(high * 2, Math.max(low / 2,
    lognormal(Math.sqrt(low * high), (Math.log(high) - Math.log(low)) / (2 * 1.6449))));
}
// Only key/button releases use a separate deadline after cancellation. Do not
// use this progress object for a key-down, text insertion, click or movement.
function releaseProgress(progress) {
  if (!progress.signal.aborted) return progress;
  const signal = AbortSignal.timeout(1000);
  return { ...progress, signal, async race(promise) {
    signal.throwIfAborted();
    let rejectAbort;
    const aborted = new Promise((_, reject) => { rejectAbort = reject; });
    const stop = () => rejectAbort(signal.reason);
    signal.addEventListener('abort', stop, { once: true });
    try {
      return await Promise.race([...(Array.isArray(promise) ? promise : [promise]), aborted]);
    } finally { signal.removeEventListener('abort', stop); }
  }};
}
async function press(keyboard, progress, key, options) {
  if (!key || key.length > 256) throw new Error('Key combination limit');
  const state = keyboard._stealthishTyping;
  if (state.shortcutBusy) throw new Error('Concurrent key press');
  let count = 0, dispatched = 0, token = '';
  state.shortcutBusy = true;
  try {
    for (const character of key) {
      if (character === '+' && token) {
        if (count === state.shortcutKeys.length) throw new Error('Key combination limit');
        state.shortcutKeys[count++] = token;
        token = '';
      } else token += character;
    }
    if (!token || count === state.shortcutKeys.length) throw new Error('Key combination limit');
    state.shortcutKeys[count++] = token;
    // Validate the complete chord before pressing its first modifier.
    for (let index = 0; index < count; ++index) keyboard._keyDescriptionForString(state.shortcutKeys[index]);
    for (let index = 0; index < count; ++index) {
      ++dispatched;
      await keyboard.down(progress, state.shortcutKeys[index]);
    }
    await progress.wait(options.delay ?? hold());
  } finally {
    const cleanup = releaseProgress(progress);
    let failed;
    for (let index = dispatched - 1; index >= 0; --index) {
      try { await keyboard.up(cleanup, state.shortcutKeys[index]); }
      catch (error) { failed ??= error; }
    }
    for (let index = 0; index < count; ++index) state.shortcutKeys[index] = '';
    state.shortcutBusy = false;
    if (failed) throw failed;
  }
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
      // CR and LF both press Enter. A CRLF pair represents one line break.
      if (previous === '\r' && key === '\n') {
        previous = key;
        continue;
      }
      let at = lastPress === undefined ? performance.now() : lastPress + (options?.delay ?? keyGap(previous, key));
      const shifted = /^[A-Z@#!$%^&*()_+{}|:"<>?~]$/.test(key);
      // Insert literal whitespace as text. A Tab key press would move focus.
      const textOnly = key.codePointAt(0) > 127 || key === '\t' || key === '\v' || key === '\f';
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
    const cleanup = releaseProgress(progress);
    let failed;
    for (const release of state.releases) {
      if (release.active) {
        try { await keyboard.up(cleanup, !state.shift && /^[A-Z]$/.test(release.key) ? release.key.toLowerCase() : release.key); }
        catch (error) { failed ??= error; }
        release.active = false;
      }
    }
    if (state.shift) {
      try { await keyboard.up(cleanup, 'Shift'); }
      catch (error) { failed ??= error; }
    }
    state.shift = false;
    state.shiftDue = undefined;
    if (failed) throw failed;
  }
}
async function wheel(mouse, progress, deltaX, deltaY) {
  if (!Number.isFinite(deltaX) || !Number.isFinite(deltaY) || Math.max(Math.abs(deltaX), Math.abs(deltaY)) > 100000)
    throw new Error('Wheel distance limit');
  const notch = process.platform === 'win32' ? 100 : 120;
  const steps = Math.ceil(Math.max(Math.abs(deltaX), Math.abs(deltaY)) / notch);
  if (steps === 0) return;
  invariant(steps <= 1000);
  const plan = mouse._stealthishPointer;
  const directionX = Math.sign(deltaX), directionY = Math.sign(deltaY);
  if (performance.now() - plan.wheelLast > 1000 || plan.wheelX !== directionX || plan.wheelY !== directionY)
    plan.wheelRemaining = 0;
  plan.wheelX = directionX; plan.wheelY = directionY;
  let sentX = 0, sentY = 0;
  for (let index = 0; index < steps; ++index) {
    // A finger movement can span successive one-notch API calls. Retain the
    // burst until its end, a direction change or a pause; a transport boundary
    // is not a new physical gesture. Use the reviewed fast/slow wheel timing.
    if (plan.wheelRemaining === 0) {
      plan.wheelRemaining = Math.floor(random(2, 6));
      await progress.wait(random(250, 600) + random(40, 120));
    } else {
      await progress.wait(random(100, 200));
    }
    // Use full notches, followed by the exact remaining distance. A diagonal
    // scroll retains its direction; never round a requested distance away.
    const fraction = Math.min(1, (index + 1) * notch / Math.max(Math.abs(deltaX), Math.abs(deltaY)));
    const x = index + 1 === steps ? deltaX : deltaX * fraction;
    const y = index + 1 === steps ? deltaY : deltaY * fraction;
    await mouse._raw.wheel(progress, mouse._x, mouse._y, mouse._buttons,
      mouse._keyboard._modifiers(), x - sentX, y - sentY);
    sentX = x; sentY = y;
    plan.wheelLast = performance.now();
    --plan.wheelRemaining;
    invariant(plan.wheelRemaining >= 0);
    invariant(plan.wheelRemaining <= 4);
  }
  invariant(sentX === deltaX);
  invariant(sentY === deltaY);
}
const DATE_PATTERNS = {
  date: /^(?<year>\d{4,6})-(?<month>\d{2})-(?<day>\d{2})$/,
  month: /^(?<year>\d{4,6})-(?<month>\d{2})$/,
  week: /^(?<year>\d{4,6})-W(?<week>\d{2})$/,
  time: /^(?<hour>\d{2}):(?<minute>\d{2})(?::(?<second>\d{2})(?:\.(?<millisecond>\d{1,3}))?)?$/,
  'datetime-local': /^(?<year>\d{4,6})-(?<month>\d{2})-(?<day>\d{2})T(?<hour>\d{2}):(?<minute>\d{2})(?::(?<second>\d{2})(?:\.(?<millisecond>\d{1,3}))?)?$/,
};
// Inspect through the existing utility world; never set the field value or its
// selection from script. Handle identity, frame routing and shadow roots stay in
// the driver. Return lengths, not field contents, to the motor layer.
async function fieldState(element, progress, requireEditable, frameVisible = true, beforeEntry = false) {
  return await progress.race(element.evaluateInUtility(async ([injected, node, options]) => {
    const target = injected.retarget(node, 'follow-label');
    if (!target || !target.isConnected) return 'error:notconnected';
    const tag = target.nodeName.toLowerCase();
    const inputType = tag === 'input' ? target.type.toLowerCase() : '';
    // A known field restriction is not a transient visibility problem. Only the
    // initial check, before focus or typing, can guarantee that no input was sent.
    if (options.beforeEntry) {
      if (injected.elementState(target, 'disabled').matches)
        throw injected.createStacklessError('ELEMENT_DISABLED');
      if (target.readOnly === true || target.getAttribute('aria-readonly') === 'true')
        throw injected.createStacklessError('ELEMENT_READ_ONLY');
      if (options.requireEditable && tag !== 'input' && tag !== 'textarea' && !target.isContentEditable)
        throw injected.createStacklessError('ELEMENT_NOT_EDITABLE');
    }
    // Colour controls do not satisfy the driver's editable state. Reach our
    // explicit unsupported-operation result instead of waiting for that state.
    const states = options.requireEditable && inputType !== 'color' ? ['visible', 'enabled', 'editable'] : ['visible', 'enabled'];
    const missing = await injected.checkElementStates(target, states, options.frameVisible);
    if (missing) return missing;
    const editable = target.isContentEditable;
    const active = target.getRootNode().activeElement;
    const focused = active === target || (active && target.contains(active));
    const text = tag === 'input' || tag === 'textarea' ? target.value : editable ? target.textContent : '';
    const textField = tag === 'textarea' || editable || (tag === 'input' &&
      ['', 'email', 'number', 'password', 'search', 'tel', 'text', 'url'].includes(inputType));
    const documentKeys = !textField && target.tabIndex < 0 && (!active || active === document.body || active === document.documentElement);
    return { kind: textField ? 'text' : 'native', tag, inputType, focused: !!focused, documentKeys,
      length: text.length, caretEnd: target.selectionStart === text.length && target.selectionEnd === text.length };
  }, { requireEditable, frameVisible, beforeEntry }));
}
async function wheelInto(element, progress, deadline) {
  let stationary = 0, previousX = NaN, previousY = NaN;
  for (let step = 0; step < 80 && performance.now() < deadline; ++step) {
    const plan = await progress.race(element.evaluateInUtility(([injected, node]) => {
      const target = injected.retarget(node, 'follow-label');
      if (!target || !target.isConnected) return {done:true};
      const rect = target.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) return {done:true};
      let area = {left:0,top:0,right:innerWidth,bottom:innerHeight}, scrollable = true;
      // First expose the target's scroll container, then scroll inside it. A
      // partially visible target remains subject to the driver's hit checks.
      if (rect.right > 0 && rect.left < innerWidth && rect.bottom > 0 && rect.top < innerHeight) {
        let parent = target.parentElement;
        for (let depth = 0; parent && depth < 64; ++depth, parent = parent.parentElement) {
          const style = getComputedStyle(parent), box = parent.getBoundingClientRect();
          if (!/auto|scroll|hidden|clip/.test(style.overflowX + ' ' + style.overflowY)) continue;
          const bounds = {left:Math.max(0,box.left),top:Math.max(0,box.top),right:Math.min(innerWidth,box.right),bottom:Math.min(innerHeight,box.bottom)};
          if (bounds.right <= bounds.left || bounds.bottom <= bounds.top) continue;
          if (rect.right <= bounds.left || rect.left >= bounds.right || rect.bottom <= bounds.top || rect.top >= bounds.bottom) {
            area = bounds;
            scrollable = /auto|scroll/.test(style.overflowX + ' ' + style.overflowY);
          }
        }
      }
      const overlap = rect.right > area.left && rect.left < area.right && rect.bottom > area.top && rect.top < area.bottom;
      if (overlap || !scrollable) return {done:true};
      const width = area.right-area.left, height = area.bottom-area.top;
      const dx = rect.right <= area.left ? rect.left-area.left : rect.left >= area.right ? rect.right-area.right : 0;
      const dy = rect.bottom <= area.top ? rect.top-area.top : rect.top >= area.bottom ? rect.bottom-area.bottom : 0;
      return {done:false, left:rect.left, top:rect.top, x:(area.left+area.right)/2, y:(area.top+area.bottom)/2,
        dx:Math.max(-width*0.7,Math.min(width*0.7,dx)), dy:Math.max(-height*0.7,Math.min(height*0.7,dy))};
    }, {}));
    if (!plan || typeof plan !== 'object' || plan.done) return;
    if (plan.left === previousX && plan.top === previousY) ++stationary;
    else stationary = 0;
    if (stationary >= 3) return;
    previousX = plan.left; previousY = plan.top;
    const box = await element.boundingBox(progress);
    if (!box) return;
    // The driver's box is in top-level coordinates; DOM geometry is frame-local.
    await element._page.mouse.move(progress, box.x-plan.left+plan.x, box.y-plan.top+plan.y);
    await wheel(element._page.mouse, progress, plan.dx, plan.dy);
    await progress.wait(random(65,145));
  }
}
async function scroll(element, progress) {
  // Wheel input is best-effort within a small part of the action budget. Long
  // documents and clipped containers keep the driver's normal visibility path.
  const deadline = performance.now() + 5000;
  let depth = 0, frame = element._frame;
  for (; depth < 16 && frame.parentFrame(); ++depth) frame = frame.parentFrame();
  if (frame.parentFrame()) return;
  // Walk outer frames first. No recursive calls or page-script scrolling.
  for (let level = depth; level > 0; --level) {
    frame = element._frame;
    for (let index = 1; index < level; ++index) frame = frame.parentFrame();
    const handle = await frame.frameElement(progress);
    try { await wheelInto(handle, progress, deadline); }
    finally { await handle.dispose(); }
  }
  await wheelInto(element, progress, deadline);
}
// On macOS End scrolls the document; Command+Down moves the insertion point.
function endOfField(tag) {
  if (process.platform === 'darwin') return 'Meta+ArrowDown';
  return tag === 'input' ? 'End' : 'ControlOrMeta+End';
}
async function focus(element, progress, options, mode, frameVisible = true) {
  invariant(mode === 'fill' || mode === 'type' || mode === 'press');
  const before = await element._retryAction(progress, 'focus', action =>
    fieldState(element, action, mode === 'fill', frameVisible, mode === 'type'), options);
  if (typeof before === 'string') return before;
  if (before.length > 65536) throw new Error('Input text limit');
  await progress.wait(mode === 'press' ? random(50, 150) : random(1000, 2000));
  if (!before.focused) {
    // Clicking a native select opens its picker. Arrow keys would then move a
    // pending highlight instead of changing the value submitted by the form.
    const select = before.tag === 'select';
    const result = select ? await element._focus(progress, false)
      : await element._click(progress, options, false, frameVisible);
    if (result !== 'done') return result;
    const after = await fieldState(element, progress, mode === 'fill', frameVisible);
    if (typeof after === 'string') throw new Error('Input target changed after focus');
    if (!after.focused && (select || mode === 'fill' || !after.documentKeys)) throw new Error('Input target did not receive focus');
    if (mode === 'type' && after.kind === 'text' && !after.caretEnd) {
      await element._page.keyboard.press(progress, endOfField(after.tag));
    }
  }
  await progress.wait(random(100, 250));
  return 'done';
}
async function fill(element, progress, value, options, frameVisible, box) {
  if (value.length > 65536) throw new Error('Input text limit');
  const info = await element._retryAction(progress, 'fill', action =>
    fieldState(element, action, true, frameVisible, true), options);
  if (typeof info === 'string') return info;
  const keyboard = element._page.keyboard;
  if (info.kind !== 'text') {
    if (info.inputType === 'color') throw new Error('UNSUPPORTED: Input opens a native colour picker');
    value = value.trim();
    if (info.inputType === 'range') {
      const range = await progress.race(element.evaluateInUtility(([injected,node]) => {
        const target = injected.retarget(node, 'follow-label');
        if (!target || !target.isConnected) throw new Error('Input target disconnected');
        const style = getComputedStyle(target), box = target.getBoundingClientRect();
        return { min: target.min === '' ? 0 : Number(target.min), max: target.max === '' ? 100 : Number(target.max),
          step: target.step === 'any' ? 0 : target.step === '' ? 1 : Number(target.step),
          width: box.width, height: box.height, borderX: parseFloat(style.borderLeftWidth), borderY: parseFloat(style.borderTopWidth),
          vertical: style.writingMode.startsWith('vertical'), rtl: style.direction === 'rtl' };
      }, {}));
      if (!value || !Number.isFinite(Number(value)) || !Number.isFinite(range.min) || !Number.isFinite(range.max) ||
          !Number.isFinite(range.step) || range.step < 0 || range.max < range.min) throw new Error('Invalid slider value or bounds');
      let wanted = Math.min(range.max, Math.max(range.min, Number(value)));
      if (range.step) wanted = Math.min(range.max, range.min + Math.round((wanted-range.min)/range.step)*range.step);
      let fraction = range.max === range.min ? 0.5 : (wanted-range.min)/(range.max-range.min);
      if (range.rtl && !range.vertical) fraction = 1-fraction;
      const inset = Math.min(8, (range.vertical ? range.height : range.width)/4);
      const position = { x: range.width/2-range.borderX, y: range.height/2-range.borderY };
      if (range.vertical) position.y = range.height-inset-fraction*(range.height-2*inset)-range.borderY;
      else position.x = inset+fraction*(range.width-2*inset)-range.borderX;
      await progress.wait(random(1000,2000));
      const clicked = await element._click(progress, {...options,position}, false, frameVisible);
      if (clicked !== 'done') throw new Error('Slider target changed');
      for (let index=0; index<400; ++index) {
        const current = Number(await element.inputValue(progress));
        if (!Number.isFinite(current)) throw new Error('Invalid slider observation');
        if (Math.abs(current-wanted)<1e-9) return 'done';
        const increase = current < wanted;
        const key = increase !== range.rtl ? 'ArrowRight' : 'ArrowLeft';
        await keyboard.press(progress,key);
        await progress.wait(random(40,110));
        if (Number(await element.inputValue(progress)) === current) break;
      }
      throw new Error('Slider did not reach the requested value');
    }
    const pattern = DATE_PATTERNS[info.inputType];
    const parts = pattern?.exec(value)?.groups;
    if (!parts) throw new Error('Unsupported field or malformed native date/time value');
    const state = keyboard._stealthishTyping;
    if (state.fieldBusy) throw new Error('Concurrent native field operation');
    state.fieldBusy = true;
    let target, queued = 0, segmentCount = 0;
    try {
      const handle = await progress.race(element._evaluateHandleInUtility(([injected,node]) => injected.retarget(node,'follow-label'), {}));
      if (typeof handle === 'string') throw new Error('Native editor disappeared');
      target = handle;
      if (!target._objectId) throw new Error('Native editor disappeared');
      const session = element._page.delegate._sessionForHandle(target)._client;
      const described = await progress.race(session.send('DOM.describeNode',{objectId:target._objectId,depth:-1,pierce:true}));
      const own = (await progress.race(session.send('DOM.getBoxModel',{objectId:target._objectId}))).model.border;
      const border = await progress.race(element.evaluateInUtility(([injected,node]) => {
        const style=getComputedStyle(injected.retarget(node,'follow-label'));
        return [parseFloat(style.borderLeftWidth),parseFloat(style.borderTopWidth)];
      },{}));
      state.fieldNodes[queued++]=described.node;
      for (let index=0; index<queued; ++index) {
        const node=state.fieldNodes[index];
        const attributes=node.attributes ?? [];
        let pseudo='';
        for (let at=0; at<attributes.length && at<512; at+=2) if (attributes[at]==='pseudo') pseudo=attributes[at+1];
        if (pseudo.startsWith('-webkit-datetime-edit-') && pseudo.endsWith('-field') && !pseudo.includes('wrapper')) {
          if (segmentCount===state.fieldSegments.length) throw new Error('Native editor segment limit');
          const quad=(await progress.race(session.send('DOM.getBoxModel',{backendNodeId:node.backendNodeId}))).model.border;
          const segment=state.fieldSegments[segmentCount++];
          segment.kind=pseudo.slice('-webkit-datetime-edit-'.length,-'-field'.length);
          segment.x=(quad[0]+quad[2])/2-own[0]-border[0];segment.y=(quad[1]+quad[5])/2-own[1]-border[1];
        }
        for (const group of [node.children,node.shadowRoots]) {
          if (!group) continue;
          if (queued+group.length>state.fieldNodes.length) throw new Error('Native editor node limit');
          for (const child of group) state.fieldNodes[queued++]=child;
        }
      }
      if (segmentCount===0) throw new Error('Native editor has no fields');
      state.fieldSegments.sort((left,right)=>!left.kind?1:!right.kind?-1:Math.round(left.y/4)-Math.round(right.y/4)||left.x-right.x);
      const hasAMPM=state.fieldSegments.some(segment=>segment.kind==='ampm');
      const hour24=parts.hour===undefined?0:Number(parts.hour);
      if (parts.hour!==undefined && hasAMPM) parts.hour=String(hour24%12||12).padStart(2,'0');
      if (parts.millisecond) parts.millisecond=parts.millisecond.padEnd(3,'0');
      for (let index=0; index<segmentCount; ++index)
        if (!(state.fieldSegments[index].kind in parts) && state.fieldSegments[index].kind!=='ampm')
          throw new Error('Native editor layout does not match the value');
      const previousMonth=info.inputType==='month'?Number((await element.inputValue(progress)).slice(5,7)):0;
      await progress.wait(random(1000,2000));
      const first=state.fieldSegments[0];
      const clicked=await element._click(progress,{...options,position:{x:first.x,y:first.y}},false,frameVisible);
      if (clicked!=='done') throw new Error('Native editor target changed');
      for (let index=0; index<segmentCount; ++index) {
        const kind=state.fieldSegments[index].kind;
        if (kind==='ampm') await keyboard.type(progress,hour24>=12?'P':'A',{});
        else if (info.inputType==='month' && kind==='month' && previousMonth) {
          const difference=Number(parts.month)-previousMonth;
          if (Math.abs(difference)>11) throw new Error('Invalid month');
          for (let step=0; step<Math.abs(difference); ++step) await keyboard.press(progress,difference>0?'ArrowUp':'ArrowDown');
        } else {
          const digits=parts[kind];
          invariant(digits.length<=6);
          for (const digit of digits) {await keyboard.press(progress,digit);await progress.wait(Math.min(450,Math.max(40,keyGap('',digit)-hold())));}
        }
        const advances=kind!=='year' && kind!=='ampm' && !(info.inputType==='month' && kind==='month') &&
          parts[kind]?.length >= (kind==='millisecond'?3:2);
        if (index+1<segmentCount && !advances) await keyboard.press(progress,'ArrowRight');
        await progress.wait(random(60,160));
      }
      if (await element.inputValue(progress)!==value) throw new Error('Native editor did not produce the requested value');
      return 'done';
    } finally {
      if (target) await target.dispose();
      for (let index=0; index<state.fieldNodes.length; ++index) state.fieldNodes[index]=undefined;
      for (const segment of state.fieldSegments) segment.kind='';
      state.fieldBusy=false;
    }
  }
  if (info.inputType === 'number') {
    value = value.trim();
    if (Number.isNaN(Number(value))) throw new Error('Cannot type text into input[type=number]');
  }
  const ready = await focus(element, progress, options, 'fill', frameVisible);
  if (ready !== 'done') throw new Error('Input target changed before entry');
  const current = await fieldState(element, progress, true, frameVisible);
  if (typeof current === 'string' || !current.focused) throw new Error('Input target lost focus');
  if (current.length > 65536) throw new Error('Input text limit');
  if (current.length) {
    await keyboard.press(progress, 'ControlOrMeta+A');
    await progress.wait(random(30, 80));
    await keyboard.press(progress, 'Backspace');
    await progress.wait(random(50, 150));
    const remaining = await fieldState(element, progress, true, frameVisible);
    if (typeof remaining === 'string' || !remaining.focused) throw new Error('Input target changed while clearing');
    if (remaining.length > 65536) throw new Error('Input text limit');
    if (remaining.length) {
      await keyboard.press(progress, endOfField(remaining.tag));
      for (let index = 0; index < remaining.length; ++index) {
        await keyboard.press(progress, 'Backspace');
        await progress.wait(random(15, 40));
      }
      const cleared = await fieldState(element, progress, true, frameVisible);
      if (typeof cleared === 'string' || !cleared.focused || cleared.length) throw new Error('Input could not be cleared by keyboard');
    }
  }
  // An empty fill ends after clearing. Whitespace is still input.
  if (value.length) await keyboard.type(progress, value, {});
  return 'done';
}
module.exports = { state, move, click, typingState, type, press, hold, wheel, scroll, focus, fill, checkTargetWait };


