() => {
    const root = document.documentElement;
    if (!root) return { html: '', text: '' };
    if (root.outerHTML.length > 2000000) return { tooLarge: true };
    const originals = root.querySelectorAll('*');
    if (originals.length > 50000) return { tooLarge: true };
    const copy = root.cloneNode(true);
    const copies = copy.querySelectorAll('*');
    const omit = 'script,style,noscript,template,input,textarea,select,option,[contenteditable]:not([contenteditable="false"]),[hidden],[aria-hidden="true"]';
    for (let i = 0; i < originals.length; i++) {
        if (!copy.contains(copies[i])) continue;
        const node = originals[i], style = getComputedStyle(node);
        if (node.matches(omit) || style.display === 'none' || ['hidden','collapse'].includes(style.visibility)) copies[i].remove();
    }
    const main = copy.querySelector('main,article') || copy.querySelector('body');
    return { html: copy.outerHTML, text: main?.textContent.replace(/\s+/g, ' ').trim() || '' };
}
