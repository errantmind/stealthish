() => {
    const visible = s => Array.from(document.querySelectorAll(s)).some(e => e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden');
    const title = document.title.toLowerCase(), heading = document.querySelector('main h1,h1')?.innerText.trim().toLowerCase() || '';
    const challenge = visible('iframe[src*="challenges.cloudflare.com"],iframe[src*="recaptcha/api2/bframe"],iframe[title*="challenge" i],#challenge-running,#challenge-stage,#captcha-container') || /verif(y you are|ying you are) human|human verification/.test(heading) || title === 'just a moment...' || (location.hostname==='kagi.com' && location.pathname==='/turnstile');
    const denied = /blocked by network security|^access denied$|^request blocked$/.test(heading);
    const form = visible('input[type=password],input[autocomplete=username]');
    const auth = form && (/^\/(login|signin|sign-in)(\/|$)/i.test(location.pathname) || /^(sign in|log in)( to .*)?$/i.test(heading));
    return {form, rule:denied?'ACCESS_DENIED':challenge?'CHALLENGE_REQUIRED':auth?'AUTH_REQUIRED':''};
}
