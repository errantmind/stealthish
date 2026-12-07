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
};

exports.status = connection => ({
  configured: Boolean(connection._stealthishIdentity),
  errors: connection._stealthishIdentityErrors || 0,
});

exports.before = async (session, method, params, internal) => {
  if (internal) return params;
  const connection = session._connection;
  const identity = connection._stealthishIdentity;
  if (!identity || !session._stealthishTargetType) return params;
  if (method === 'Emulation.setUserAgentOverride') return { ...params, ...identity };
  // A single promise gates every command on this target, not just debugger resume.
  // In particular, driver Runtime.evaluate calls must not beat initial metadata.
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
        if (!session._closed && !session._connection._closed)
          connection._stealthishIdentityErrors = Math.min(32, connection._stealthishIdentityErrors + 1);
        throw error;
      });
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
