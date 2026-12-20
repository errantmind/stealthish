() => {
    const root = document.documentElement;
    if (!root) return { kind: 'text', text: '' };
    const maxUnits = 2_000_000, maxNodes = 50_000;
    let units = root.outerHTML.length;
    if (units > maxUnits) return { tooLarge: true };

    // Read visibility on the live page, but build the result in an inert document.
    // Walk the composed tree: a slot replaces its fallback with its assigned nodes.
    const inert = document.implementation.createHTMLDocument('');
    const copy = inert.importNode(root, false);
    const stack = [{ nodes: root.childNodes, index: 0, parent: copy }];
    const omit = 'script,style,noscript,template,input,textarea,select,option,[contenteditable]:not([contenteditable="false"]),[hidden],[aria-hidden="true"]';
    let visited = 1;
    while (stack.length) {
        const frame = stack[stack.length - 1];
        if (frame.index === frame.nodes.length) {
            stack.pop();
            continue;
        }
        if (++visited > maxNodes) return { tooLarge: true };
        const node = frame.nodes[frame.index++];
        if (node.nodeType === Node.TEXT_NODE) {
            frame.parent.append(node.data);
            continue;
        }
        if (node.nodeType !== Node.ELEMENT_NODE || node.matches(omit) || node.isContentEditable) continue;
        const style = getComputedStyle(node);
        if (style.display === 'none' || style.visibility !== 'visible' || style.contentVisibility === 'hidden') continue;
        const clone = inert.importNode(node, false);
        frame.parent.appendChild(clone);
        let nodes = node.childNodes;
        if (node.shadowRoot) {
            units += node.shadowRoot.innerHTML.length;
            if (units > maxUnits) return { tooLarge: true };
            nodes = node.shadowRoot.childNodes;
        } else if (node instanceof HTMLSlotElement) {
            const assigned = node.assignedNodes();
            if (assigned.length) nodes = assigned;
        } else if (node instanceof HTMLDetailsElement && !node.open) {
            nodes = node.querySelectorAll(':scope > summary:first-of-type');
        }
        if (nodes.length) stack.push({ nodes, index: 0, parent: clone });
    }

    // Chrome wraps text responses in a single pre. Do not reflow or re-escape them.
    const body = copy.querySelector('body');
    if (!body) return { kind: 'text', text: '' };
    const preformatted = body.querySelector(':scope > pre:only-child');
    if (preformatted && !preformatted.childElementCount && body.childNodes.length === 1) {
        const markdown = /markdown/i.test(document.contentType) || /\.(md|markdown)$/i.test(location.pathname);
        return { kind: markdown ? 'markdown' : 'text', text: preformatted.textContent };
    }

    const main = body.querySelector('main,[role="main"]') || body.querySelector('article') || body;
    const callouts = 'aside[aria-label],[data-callout-type],[role="alert"],[role="note"]';
    const structured = main.querySelector('pre') || (main !== body && (
        main.querySelector(`table,${callouts}`) || (main.querySelector('code') && main.querySelector('h2,h3'))));
    if (!structured) {
        return { kind: 'article', html: copy.outerHTML, text: main.textContent.replace(/\s+/g, ' ').trim() };
    }

    // Keep the examples and notes in position. Drop navigation and copy controls,
    // not enclosing figures, asides or highlighter line elements.
    for (const node of main.querySelectorAll('nav,footer,button,[role="navigation"],[role="button"],svg,iframe,object,embed')) node.remove();
    for (const link of main.querySelectorAll('a[href^="#"]')) {
        const label = link.textContent.trim();
        if (!label || /^(Section titled “|Link to this section)/i.test(label)) link.remove();
    }
    // The converter reads language classes, not data attributes or brush metadata.
    for (const pre of main.querySelectorAll('pre')) {
        const code = pre.querySelector(':scope > code');
        const language = pre.dataset.language || pre.getAttribute('language') ||
            code?.dataset.language || code?.getAttribute('language') ||
            pre.closest('[class*="brush:"]')?.getAttribute('class')?.match(/\bbrush:\s*([\w+.-]+)/)?.[1];
        if (language && /^[\w+.-]{1,35}$/.test(language)) pre.classList.add('language-' + language);
    }
    for (const box of main.querySelectorAll(callouts)) {
        const label = (box.dataset.calloutType || box.getAttribute('aria-label') || '').trim().toUpperCase();
        if (!/^(DANGER|TIP|CAUTION|WARNING|NOTE|INFO|IMPORTANT)$/.test(label)) continue;
        if (box.textContent.trimStart().toUpperCase().startsWith(label + ':')) continue;
        const marker = inert.createElement('strong');
        marker.textContent = label + ':';
        box.prepend(marker, ' ');
    }
    const html = main.outerHTML;
    if (html.length > maxUnits) return { tooLarge: true };
    return { kind: 'structured', html, text: main.textContent };
}
