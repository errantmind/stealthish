'use strict';

// Private driver state only. None of this module is injected into a web page.
// Calibration publishes one identity before the persistent browser is launched.
let selected;
const trusted = new Set([
  'chrome://policy/', 'chrome://version/', 'chrome://extensions/',
  'chrome://extensions-internals/',
  'chrome-extension://ddkjiahejlhfcafbddmgiahcphecmpfh/dashboard.html',
]);

exports.select = payload => {
  if (selected || !payload || typeof payload.userAgent !== 'string' ||
      payload.userAgent.includes('HeadlessChrome') ||
      !payload.userAgentMetadata?.fullVersionList?.length ||
      JSON.stringify(payload).length > 8192) {
    throw new Error('IDENTITY_INVALID');
  }
  selected = Object.freeze(structuredClone(payload));
  return {};
};

exports.connect = connection => {
  connection._stealthishIdentity = selected;
  connection._stealthishIdentityErrors = 0;
  connection._stealthishClosingPopups = 0;
  connection._stealthishPopupClosed = false;
};

exports.status = connection => {
  const popupClosed = connection._stealthishPopupClosed;
  connection._stealthishPopupClosed = false;
  return {
    configured: Boolean(connection._stealthishIdentity),
    errors: connection._stealthishIdentityErrors + connection._stealthishClosingPopups,
    popupClosed,
  };
};

exports.before = async (session, method, params, internal) => {
  if (internal) return params;
  const connection = session._connection;
  const identity = connection._stealthishIdentity;
  if (!identity || !session._stealthishTargetType) return params;
  if (method === 'Emulation.setUserAgentOverride') return { ...params, ...identity };
  // One initialization per target, shared by all commands in the startup batch.
  if (!session._stealthishIdentityReady) {
    let timer;
    const timeout = new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error('IDENTITY_TARGET_TIMEOUT')), 10000);
    });
    const configure = (async () => {
      if (session._stealthishTargetType !== 'service_worker' || !session._stealthishWaiting) {
        await session.send('Emulation.setUserAgentOverride', identity, true);
        return;
      }
      // Chrome defers a new service worker's Emulation reply until startup is
      // released. Queue identity first, release startup, then require both replies.
      // Awaiting the first reply here deadlocks service-worker installation.
      const configured = session.send('Emulation.setUserAgentOverride', identity, true);
      const resumed = session.send('Runtime.runIfWaitingForDebugger', {}, true);
      await Promise.all([configured, resumed]);
    })();
    session._stealthishIdentityReady = Promise.race([configure, timeout])
      .finally(() => clearTimeout(timer))
      .catch(error => {
        if (session._closed || connection._closed) throw error;
        if (session._stealthishPopupId) {
          // Keep a failed popup blocked until the driver disposes its session.
          // A close request alone is not proof that Chrome closed the target.
          session._stealthishRejectedPopup = true;
          ++connection._stealthishClosingPopups;
          session._parentSession._sendMayFail('Target.closeTarget', { targetId: session._stealthishPopupId });
        } else {
          connection._stealthishIdentityErrors = Math.min(32, connection._stealthishIdentityErrors + 1);
        }
        throw error;
      });
  }
  // Chrome can defer a held popup's setup reply until the driver resumes it.
  // Preserve the driver's network subscription before resume so even a fast
  // first document gets its status and headers. Page operations still wait.
  if (session._stealthishPopupId && session._stealthishWaiting) {
    if (method === 'Network.enable') return params;
    if (method === 'Runtime.runIfWaitingForDebugger') {
      session._stealthishWaiting = false;
      return params;
    }
  }
  await session._stealthishIdentityReady;
  return params;
};

// Observing a website is not a user gesture. Trusted setup can deliberately
// authorize Store installation and permissions through Chrome's own UI.
exports.mayActivate = url => trusted.has(url);

exports.world = (url, requested) => {
  if (requested !== undefined) return requested ? 'utility' : 'main';
  return trusted.has(url) ? 'main' : 'utility';
};
