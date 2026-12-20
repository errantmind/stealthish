(target, expectedOrigin) => {
    // Page inspection and sign-in target validation must identify the same form.
    // Never read credential values or a consent selection.
    if (!document.documentElement) return target ? false : {form:false, rule:'', reason:'no-document', ready:false};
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
    const signInTitle = el => /^(?:sign[ -]?in|log[ -]?in|authentication required)(?:\s+(?:to|with)\s+[^\n]{1,100})?[.!:]?$/i.test(titleOf(el));
    const consentTitle = el => /^(?:before you continue(?: to .{1,100})?|consent required|review your (?:privacy|consent) (?:settings|choices)|we (?:need|value) your (?:consent|privacy)|your privacy choices)[.!:]?$/i.test(titleOf(el));
    const auxiliary = 'header,nav,aside,footer,[role="banner"],[role="navigation"],[role="complementary"]';
    const headings = 'h1,h2,h3,[role="heading"]';
    const accountFields = 'input[type="password"],input[autocomplete~="username"],input[autocomplete~="one-time-code"]';
    const fields = `${accountFields},input[type="email"]`;
    const primary = document.querySelector('main,[role="main"]') || document.body || document.documentElement;
    const heading = first(primary, 'h1,[role="heading"][aria-level="1"]', el => !el.closest(auxiliary));
    const credentials = el => first(el, fields);
    const primaryCredentials = () => first(primary, 'form', el => !el.closest(auxiliary) && credentials(el));
    // A public page can offer the same sign-in form as /login. Do not restrict
    // the page, a newsletter subscription, or an unrelated contact form.
    const optionalLogin = el => {
        if (first(el, accountFields)) return true;
        return first(el, 'input[type="email"]') && first(el, 'button,[role="button"],input[type="submit"]', button => {
            const label = button.matches('input[type="submit"]') ? button.getAttribute('value') : titleOf(button);
            return /^(?:continue with e-?mail|sign[ -]?in|log[ -]?in|send (?:a )?(?:sign[ -]?in|login|magic) link)[.!]?$/i.test(label || '');
        });
    };
    const modal = 'dialog:modal,[role="dialog"][aria-modal="true"],[role="alertdialog"][aria-modal="true"]';
    const form = !!first(document, accountFields);
    const title = titleOf(heading), body = (primary.innerText || '').slice(0, 24000);
    const route = ((location.hostname === 'kagi.com' || location.hostname === 'www.kagi.com') && location.pathname === '/turnstile') || /^\/(?:sorry|captcha)(?:\/|$)/i.test(location.pathname);
    const headingCheck = /verif(?:y|ying|ication).{0,30}(?:human|browser)|human verification|security check|are you a robot/i.test(title) || document.title.toLowerCase() === 'just a moment...';
    const traffic = /our systems have detected unusual traffic from your computer network/i.test(body);
    const challengeForm = first(document, '#captcha-form,#challenge-form,#captcha-container,.anomaly-modal');
    const grid = first(document, 'iframe[src*="recaptcha/api2/bframe"],iframe[src*="hcaptcha"][title*="main content" i],iframe[src*="hcaptcha"][src*="frame=challenge"]');
    const widget = first(document, 'iframe[src*="challenges.cloudflare.com"],iframe[src*="recaptcha"][title*="captcha" i],iframe[src*="hcaptcha"],.g-recaptcha,.h-captcha,.cf-turnstile');
    const checking = first(document, '#challenge-running,#cf-challenge-running');
    const verification = route || headingCheck || traffic || challengeForm || grid;
    let rule = '', reason = '', signIn;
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
    } else {
        const dialog = first(document, modal, el => credentials(el) && first(el, headings, signInTitle));
        if (dialog) signIn = first(dialog, 'form', credentials) || dialog;
        else if (signInTitle(heading) || /^\/(?:login|signin|sign-in)(?:\/|$)/i.test(location.pathname)) signIn = primaryCredentials();
        if (signIn) { rule = 'AUTH_REQUIRED'; reason = 'sign-in-document-or-dialog'; }
    }
    if (target) {
        // A locator supplies the exact element. A global key or visual click on a
        // public page can also land in the optional form, but cannot authorize it.
        if (!(target instanceof Element)) {
            target = target.focused ? document.activeElement : document.elementFromPoint(target.x, target.y);
        }
        if (rule && !signIn) return false;
        const owner = target?.form || target?.closest('form');
        if (!signIn && owner && optionalLogin(owner)) signIn = owner;
        if (!expectedOrigin) return !signIn;
        if (!signIn || !target || window !== window.top || location.origin !== expectedOrigin || !visible(target)) return false;
        if (!signIn.contains(target) || (target.form && target.form !== signIn)) return false;
        if (!target.matches('input:not([type]),input:is([type="text"],[type="email"],[type="password"],[type="tel"],[type="number"],[type="submit"],[type="button"]),button,[role="button"]')) return false;
        if (signIn.querySelector('input[autocomplete~="new-password"]')) return false;
        const sameOrigin = url => URL.parse(url, location.href)?.origin === expectedOrigin;
        if (target.form && !sameOrigin(target.form.action)) return false;
        if (target.hasAttribute('formaction') && !sameOrigin(target.formAction)) return false;
        // Enter in a text field can activate a different submitter with its own endpoint.
        const submitter = target.form?.querySelector(':default[formaction]');
        if (submitter && !sameOrigin(submitter.formAction)) return false;
        return true;
    }
    const optional = !rule && (form || !!first(document, 'input[type="email"]')) && !!first(document, 'form', optionalLogin);
    if (!rule && incomplete) { rule = 'CONTENT_LIMIT'; reason = 'inspection-limit'; }
    return {form:form || optional, optional, rule, reason, ready: !!document.body && document.readyState !== 'loading', documentReady:document.readyState, documentOrigin:performance.timeOrigin};
}
