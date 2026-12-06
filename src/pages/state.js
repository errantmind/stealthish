() => {
    // Return states only. Never read the values of credentials or consent controls.
    if (!document.documentElement) return {form:false, rule:'', ready:false};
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
    const headings = 'h1,h2,h3,[role="heading"]', fields = 'input[type="password"],input[autocomplete="username"],input[type="email"]';
    const primary = document.querySelector('main,[role="main"]') || document.body || document.documentElement;
    const heading = first(primary, 'h1,[role="heading"][aria-level="1"]', el => !el.closest(auxiliary));
    const primaryCredentials = () => first(primary, 'form', el => !el.closest(auxiliary) && first(el, fields));
    const modal = 'dialog:modal,[role="dialog"][aria-modal="true"],[role="alertdialog"][aria-modal="true"]';
    const form = !!first(document, 'input[type="password"],input[autocomplete="username"]');
    let rule = '';
    const title = titleOf(heading);
    if (/blocked by network security|^(?:access denied|request blocked|sorry, you have been blocked)[.!]?$/i.test(title)) rule = 'ACCESS_DENIED';
    else if (/^(?:please )?verify you are human(?: to continue)?[.!]?$/i.test(title) || first(document, 'iframe[src*="recaptcha/api2/bframe"],iframe[src*="hcaptcha"][title*="challenge" i]')) rule = 'CHALLENGE_REQUIRED';
    // A progress message or embedded widget does not prove that a person must click. Both states stop automation.
    else if (first(document, 'iframe[src*="challenges.cloudflare.com"],iframe[title*="challenge" i],#challenge-running,#challenge-stage,#captcha-container') || /verifying you are human|human verification/i.test(title) || document.title.toLowerCase() === 'just a moment...' || (location.hostname === 'kagi.com' && location.pathname === '/turnstile')) rule = 'VERIFICATION_PENDING';
    else if (first(document, modal, el => first(el, 'form[action*="consent" i]') || first(el, headings, consentTitle)) || (location.hostname.startsWith('consent.') && first(primary, 'form')) || (consentTitle(heading) && first(primary, 'form', el => !el.closest(auxiliary)))) rule = 'CONSENT_REQUIRED';
    else if (first(document, modal, el => first(el, fields) && first(el, headings, signInTitle)) || ((signInTitle(heading) || /^\/(?:login|signin|sign-in)(?:\/|$)/i.test(location.pathname)) && primaryCredentials())) rule = 'AUTH_REQUIRED';
    if (!rule && incomplete) rule = 'CONTENT_LIMIT';
    return {form, rule, ready: !!document.body && document.readyState !== 'loading'};
}
