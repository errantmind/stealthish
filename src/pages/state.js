() => {
    // Inspect visible structure, never credential values or a consent selection.
    if (!document.documentElement) return {form:false, rule:'', reason:'no-document', ready:false};
    const visible = el => {
        if (!el.checkVisibility({checkOpacity:true, checkVisibilityCSS:true})) return false;
        const box = el.getBoundingClientRect();
        return box.width > 1 && box.height > 1;
    };
    let incomplete = false;
    const first = (root, selector, accept) => {
        const nodes = root.querySelectorAll(selector), limit = Math.min(256, nodes.length);
        for (let i = 0; i < limit; i++) {
            const el = nodes[i];
            if (visible(el) && (!accept || accept(el))) return el;
        }
        if (nodes.length > limit) incomplete = true;
    };
    const titleOf = el => (el?.innerText || '').slice(0, 256).trim();
    const loginTitle = el => /^(?:sign[ -]?in|log[ -]?in|authentication required)(?:\s+(?:to|with)\s+[^\n]{1,100})?[.!:]?$/i.test(titleOf(el));
    const consentTitle = el => /^(?:before you continue(?: to .{1,100})?|consent required|review your (?:privacy|consent) (?:settings|choices)|we (?:need|value) your (?:consent|privacy)|your privacy choices)[.!:]?$/i.test(titleOf(el));
    const auxiliary = 'header,nav,aside,footer,[role="banner"],[role="navigation"],[role="complementary"]';
    const headings = 'h1,h2,h3,[role="heading"]';
    const credentials = 'input[type="password"],input[autocomplete~="username"],input[autocomplete~="one-time-code"]';
    const fields = `${credentials},input[type="email"]`;
    const primary = document.querySelector('main,[role="main"]') || document.body || document.documentElement;
    const heading = first(primary, 'h1,[role="heading"][aria-level="1"]', el => !el.closest(auxiliary));
    const primaryCredentials = () => first(primary, 'form', el => !el.closest(auxiliary) && first(el, fields));
    const modal = 'dialog:modal,[role="dialog"][aria-modal="true"],[role="alertdialog"][aria-modal="true"]';
    // A login form describes the page. It never restricts browser actions.
    const login = !!first(document, modal, el => first(el, fields) && first(el, headings, loginTitle))
        || ((loginTitle(heading) || /^\/(?:login|signin|sign-in)(?:\/|$)/i.test(location.pathname)) && !!primaryCredentials());
    const form = login || !!first(document, credentials) || !!first(document, 'input[type="email"]', el =>
        el.form && first(el.form, 'button,[role="button"]', button => /^(?:continue with e-?mail|sign[ -]?in|log[ -]?in)$/i.test(titleOf(button))));
    const title = titleOf(heading), body = (primary.innerText || '').slice(0, 24000);
    const route = ((location.hostname === 'kagi.com' || location.hostname === 'www.kagi.com') && location.pathname === '/turnstile') || /^\/(?:sorry|captcha)(?:\/|$)/i.test(location.pathname);
    const headingCheck = /verif(?:y|ying|ication).{0,30}(?:human|browser)|human verification|security check|are you a robot/i.test(title) || document.title.toLowerCase() === 'just a moment...';
    const traffic = /our systems have detected unusual traffic from your computer network/i.test(body);
    const challengeForm = first(document, '#captcha-form,#challenge-form,#captcha-container,.anomaly-modal');
    const grid = first(document, 'iframe[src*="recaptcha/api2/bframe"],iframe[src*="hcaptcha"][title*="main content" i],iframe[src*="hcaptcha"][src*="frame=challenge"]');
    const widget = first(document, 'iframe[src*="challenges.cloudflare.com"],iframe[src*="recaptcha"][title*="captcha" i],iframe[src*="hcaptcha"],.g-recaptcha,.h-captcha,.cf-turnstile');
    const checking = first(document, '#challenge-running,#cf-challenge-running');
    const verification = route || headingCheck || traffic || challengeForm || grid;
    let rule = '', reason = '';
    if (/blocked by network security|^(?:access denied|request blocked|sorry, you have been blocked)[.!]?$/i.test(title)) {
        rule = 'ACCESS_DENIED'; reason = 'denial-heading';
    } else if (verification && /verification (?:has )?failed|challenge (?:has )?failed|too many (?:verification )?attempts/i.test(body)) {
        rule = 'VERIFICATION_FAILED'; reason = 'verification-failed';
    } else if (grid || (verification && !checking && (widget || first(primary, 'input[type="checkbox"],button,input[type="submit"]')))) {
        rule = 'CHALLENGE_REQUIRED'; reason = grid ? 'visible-challenge-grid' : 'verification-control';
    } else if (verification || checking || first(document, '#challenge-stage')) {
        rule = 'VERIFICATION_PENDING'; reason = route ? 'verification-route' : traffic ? 'unusual-traffic' : 'verification-document';
    } else if (first(document, modal, el => first(el, 'form[action*="consent" i]') || first(el, headings, consentTitle)) || (location.hostname.startsWith('consent.') && first(primary, 'form')) || (consentTitle(heading) && first(primary, 'form', el => !el.closest(auxiliary)))) {
        rule = 'CONSENT_REQUIRED'; reason = 'consent-document-or-dialog';
    }
    if (!rule && incomplete) { rule = 'CONTENT_LIMIT'; reason = 'inspection-limit'; }
    return {form, login, rule, reason, ready: !!document.body && document.readyState !== 'loading', documentReady:document.readyState, documentOrigin:performance.timeOrigin};
}
