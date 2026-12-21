(first, options) => {
    // Called either on the page or on a previously resolved Playwright locator.
    let target = options ? first : undefined;
    const {view, generation, offset = 0, query} = options || first;
    const visual = view === 'visual';
    const indexing = visual || view === 'outline' || view === 'find';
    const root = document.documentElement;
    const maxUnits = 2_000_000, maxNodes = 50_000;
    if (!root || !document.body) return {loading: true};
    const key = Symbol.for('document-observations');
    let state;
    if (indexing) {
        // Private to the driver's utility world. No DOM attributes, listeners or persistent node handles.
        state = globalThis[key];
        if (state?.generation !== generation) {
            state = {
                generation, nodes: [], ids: new WeakMap(), scrollers: [],
                geometry() {
                    return this.scrollers.map(weak => {
                        const node = weak.deref();
                        if (!node?.isConnected) return {detached: true};
                        const rect = node.getBoundingClientRect();
                        return {ref: this.ids.get(node), tag: node.localName,
                            rect: [Math.round(rect.x), Math.round(rect.y), node.clientWidth, node.clientHeight],
                            position: [node.scrollLeft, node.scrollTop], extent: [node.scrollWidth, node.scrollHeight]};
                    });
                },
            };
            globalThis[key] = state;
        }
        if (first.nodeIndex !== undefined) {
            target = state.nodes[first.nodeIndex]?.deref();
            if (!target?.isConnected || target.ownerDocument !== document) return {stale: true};
        }
    }
    let exhausted = false;
    function reference(node) {
        const current = state.ids.get(node);
        if (current) return current;
        if (state.nodes.length >= 8192) {
            exhausted = true;
            return undefined;
        }
        const id = generation + '.d' + state.nodes.length;
        state.ids.set(node, id);
        state.nodes.push(new WeakRef(node));
        return id;
    }
    const headings = 'h1,h2,h3,h4,h5,h6,[role="heading"]';
    const rank = node => {
        const declared = Number(node.getAttribute('aria-level'));
        if (Number.isSafeInteger(declared) && declared > 0) return declared;
        return /^H[1-6]$/.test(node.tagName) ? Number(node.tagName[1]) : 2;
    };
    const compact = text => text.replace(/\s+/g, ' ').trim();
    const landmarks = 'article,main,aside,nav,[role="main"],[role="article"],[role="navigation"],[role="complementary"]';
    const skip = 'script,style,noscript,template,input,textarea,select,option,[contenteditable]:not([contenteditable="false"]),[hidden],[aria-hidden="true"]';
    const scroll = document.scrollingElement || root;
    const scrollers = [];
    const scrollable = new WeakSet();
    const structure = {headings: 0, collapsed: 0, scrollRegions: 0, frames: 0};
    const entries = [];
    let total = 0;
    // A visual response includes only a small, complete heading list. Explicit
    // outline/find reads are paged in document order, with no importance ranking.
    function entry(node, kind, label, extra) {
        if (total++ < offset || entries.length >= (visual ? 8 : 64)) return;
        const name = label.length > 240 ? label.slice(0, 239) + '…' : label;
        entries.push({ref: reference(node), kind, ...extra, label: name.toWellFormed()});
    }

    // Traverse rendered light DOM, slots and open shadow trees in the same order
    // for every view. Index limits apply to visible text, not serialized HTML.
    let units = 0, limit;
    const inert = document.implementation.createHTMLDocument('');
    const copy = inert.importNode(document.body, false);
    const originals = new WeakMap();
    originals.set(copy, document.body);
    const copies = new WeakMap();
    const stack = [{nodes: [document.body], index: 0, parent: copy}];
    let selected, visited = 0;
    while (stack.length) {
        const frame = stack[stack.length - 1];
        if (frame.index === frame.nodes.length) {
            stack.pop();
            continue;
        }
        if (++visited > maxNodes) { limit = 'nodes'; break; }
        const node = frame.nodes[frame.index++];
        if (node.nodeType === Node.TEXT_NODE) {
            if (visual) continue;
            units += node.length;
            if (units > maxUnits) { limit = 'text'; break; }
            frame.parent.append(node.data);
            continue;
        }
        if (node.nodeType !== Node.ELEMENT_NODE || node.matches(skip) || node.isContentEditable) continue;
        const style = getComputedStyle(node);
        if (style.display === 'none' || style.visibility !== 'visible' || style.contentVisibility === 'hidden') continue;
        if (node.matches('frame,iframe')) ++structure.frames;
        if (indexing) {
            if (node.matches(headings)) {
                ++structure.headings;
                if (visual && total < 9) {
                    const name = node.getAttribute('aria-label') || (!node.querySelector('[contenteditable],input,textarea,select') && node.innerText);
                    if (name && name.length <= 240) entry(node, 'heading', compact(name), {level: rank(node)});
                }
            }
            if (node.matches('details:not([open]),[aria-expanded="false"]')) ++structure.collapsed;
            const vertical = /^(auto|scroll|overlay)$/.test(style.overflowY) && node.scrollHeight > node.clientHeight + 1;
            const horizontal = /^(auto|scroll|overlay)$/.test(style.overflowX) && node.scrollWidth > node.clientWidth + 1;
            if (node !== scroll && (vertical || horizontal) && node.clientWidth && node.clientHeight) {
                ++structure.scrollRegions;
                scrollable.add(node);
                const rect = node.getBoundingClientRect();
                if (visual && scrollers.length < 8 && rect.bottom > 0 && rect.right > 0 && rect.top < innerHeight && rect.left < innerWidth) {
                    reference(node);
                    scrollers.push(new WeakRef(node));
                }
            }
        }
        const clone = visual || node === document.body ? copy : inert.importNode(node, false);
        if (clone !== copy) {
            frame.parent.appendChild(clone);
            if (indexing) {
                originals.set(clone, node);
                copies.set(node, clone);
                if (scrollable.has(node)) clone.setAttribute('data-observed-scroll', '');
                else clone.removeAttribute('data-observed-scroll');
            }
        }
        if (target === node) selected = clone;
        let nodes = node.childNodes;
        if (node.shadowRoot) {
            nodes = node.shadowRoot.childNodes;
        } else if (node instanceof HTMLSlotElement) {
            const assigned = node.assignedNodes();
            if (assigned.length) nodes = assigned;
        } else if (node instanceof HTMLDetailsElement && !node.open) {
            nodes = node.querySelectorAll(':scope > summary:first-of-type');
        }
        if (nodes.length) stack.push({nodes, index: 0, parent: clone});
    }
    if (visual) {
        state.scrollers = scrollers;
        const regions = state.geometry();
        const summary = {viewport: [innerWidth, innerHeight], scroll: {tag: scroll.localName,
            position: [scrollX, scrollY], extent: [scroll.scrollWidth, scroll.scrollHeight]},
            regions, structure, readyState: document.readyState, limit: limit || (exhausted ? 'references' : undefined),
            incomplete: !!limit || exhausted || structure.frames > 0 || regions.length < structure.scrollRegions};
        if (!limit && structure.headings && entries.length === structure.headings) summary.headings = entries;
        return summary;
    }
    if (limit && (!indexing || (target && !selected))) return {tooLarge: limit};
    if (target && !selected) return {stale: true};

    // A plain section can wrap just the heading. Use one range across wrappers
    // for Markdown, scoped find and sub-outlines, without leaving the article.
    let main = selected || copy;
    let branch;
    if (view === 'section' || (selected && indexing && selected.matches(headings))) {
        if (!selected?.matches(headings)) return {notHeading: true};
        const boundary = selected.parentElement?.closest(landmarks) || copy;
        const level = rank(selected);
        const range = inert.createRange();
        range.selectNodeContents(boundary);
        range.setStartBefore(selected);
        for (const next of boundary.querySelectorAll(headings)) {
            if (rank(next) <= level && selected.compareDocumentPosition(next) & Node.DOCUMENT_POSITION_FOLLOWING) {
                range.setEndBefore(next);
                break;
            }
        }
        if (indexing) {
            branch = range;
            main = boundary;
        } else {
            main = inert.createElement('div');
            main.append(range.cloneContents());
        }
    }
    if (view === 'outline') {
        const selector = `${headings},${landmarks},section,[role="region"],summary,[aria-expanded],figure,table,pre,[data-observed-scroll]`;
        for (const node of copy.querySelectorAll(selector)) {
            if (branch ? !branch.isPointInRange(node, 0) : selected && !selected.contains(node)) continue;
            const original = originals.get(node);
            const role = node.getAttribute('role') || '';
            const kind = node.matches(headings) ? 'heading' : /^[a-z-]{1,32}$/.test(role) ? role : node.localName.slice(0, 32);
            const details = {};
            if (scrollable.has(original)) details.scrollable = true;
            if (node.matches(headings)) details.level = rank(node);
            if (node.hasAttribute('aria-expanded')) details.expanded = node.getAttribute('aria-expanded') === 'true';
            if (kind === 'summary') details.expanded = node.parentElement?.hasAttribute('open') === true;
            let label = node.getAttribute('aria-label') || '';
            if (!label && node.hasAttribute('aria-labelledby')) {
                const ids = node.getAttribute('aria-labelledby').split(/\s+/, 8);
                label = ids.map(id => copies.get(original.getRootNode().getElementById(id))?.textContent || '').join(' ').trim();
            }
            if (!label && (details.level || details.expanded !== undefined)) {
                label = node.textContent.trim() || node.querySelector('img[alt]')?.getAttribute('alt') || '';
            }
            if (!label && kind === 'table') label = node.querySelector(':scope > caption')?.textContent || '';
            if (!label && kind === 'figure') label = node.querySelector(':scope > figcaption')?.textContent || '';
            if (!label && kind === 'pre') label = 'code';
            if (!label.trim() && !details.scrollable && ['figure','table','section','region'].includes(kind)) continue;
            entry(original, kind, compact(label), details);
        }
    }
    if (view === 'find') {
        // Match literal text across inline tags without joining adjacent blocks.
        const parts = [], spans = [];
        const walker = inert.createTreeWalker(main, NodeFilter.SHOW_TEXT);
        const blocks = 'p,li,td,th,caption,div,section,article,pre,dt,dd,figcaption,blockquote,summary,button,[role="button"],label,legend,' + headings;
        let lastBlock, length = 0;
        for (let count = 0; count < maxNodes; ++count) {
            const text = walker.nextNode();
            if (!text) break;
            if (branch && !branch.isPointInRange(text, 0)) continue;
            const block = text.parentElement.closest(blocks) || text.parentElement;
            if (block !== lastBlock) { parts.push('\n'); ++length; lastBlock = block; }
            const content = text.data.replace(/\s+/g, ' ');
            if (content) {
                parts.push(content);
                length += content.length;
                spans.push({end: length, block});
            }
        }
        const source = parts.join('');
        const expression = new RegExp(RegExp.escape(query.trim()), 'giu');
        let span = 0;
        for (let count = 0; count <= maxNodes; ++count) {
            const match = expression.exec(source);
            if (!match) break;
            if (count === maxNodes) { limit = 'matches'; break; }
            while (span < spans.length && spans[span].end <= match.index) ++span;
            const block = spans[span]?.block;
            if (!block) break;
            const start = Math.max(0, match.index - 72);
            entry(originals.get(block), 'match', compact(source.slice(start, expression.lastIndex + 96)), {});
        }
    }
    if (indexing) {
        if (exhausted) limit = 'references';
        const result = {entries, offset, total, structure, limit, incomplete: !!limit || structure.frames > 0};
        if (offset + entries.length < total) result.nextOffset = offset + entries.length;
        return result;
    }

    if (!selected) {
        const pre = copy.querySelector(':scope > pre:only-child');
        if (pre && !pre.childElementCount && copy.childNodes.length === 1) {
            const markdown = /markdown/i.test(document.contentType) || /\.(md|markdown)$/i.test(location.pathname);
            return {kind: markdown ? 'markdown' : 'text', text: pre.textContent};
        }
    }
    if (view === 'article') {
        // Prefer an unambiguous publisher-marked article over guessing from prose.
        const primary = copy.querySelector('main,[role="main"]') || copy;
        const articles = primary.querySelectorAll('article,[role="article"]');
        if (articles.length !== 1 || !articles[0].textContent.trim()) {
            const html = copy.outerHTML;
            if (html.length > maxUnits) return {tooLarge: 'markup'};
            return {kind: 'article', html, text: compact(primary.textContent), frames: structure.frames};
        }
        main = articles[0];
    } else if (!selected) {
        // Never choose only the first article from a collection.
        const mains = copy.querySelectorAll('main,[role="main"]');
        if (mains.length === 1 && Array.from(copy.querySelectorAll('article,[role="article"]')).every(article => mains[0].contains(article))) main = mains[0];
    }
    const content = inert.createElement('div');
    if (main === copy) content.append(...copy.childNodes);
    else content.append(main);
    if (!selected) {
        for (const node of content.querySelectorAll('nav,[role="navigation"]')) node.remove();
    }
    const frames = content.querySelectorAll('frame,iframe').length;
    for (const node of content.querySelectorAll('svg,frame,iframe,object,embed')) node.remove();
    // Editable controls were omitted during traversal. Keep their visible labels,
    // instructions and button text; converters can drop an entire form otherwise.
    for (const node of content.querySelectorAll('form,fieldset,legend,label,button,[role="button"],header,footer')) {
        if (node.matches('a[href]')) continue;
        // Separate adjacent labels, but keep interactive source tokens verbatim.
        if (node.matches('legend,label,button,[role="button"]') && !node.closest('pre,code')) {
            node.replaceWith(' ', ...node.childNodes, ' ');
        } else {
            node.replaceWith(...node.childNodes);
        }
    }
    for (const link of content.querySelectorAll('a[href^="#"]')) {
        const label = link.textContent.trim();
        if (!label || /^(Section titled “|Link to this section)/i.test(label)) link.remove();
    }
    // A table used to lay out preformatted columns must not flatten all
    // preformatted text into Markdown table cells. Keep each column intact.
    for (const table of content.querySelectorAll('pre table')) {
        const wrapper = table.closest('pre');
        if (!wrapper || !content.contains(wrapper) || wrapper.textContent !== table.textContent) continue;
        const columns = table.querySelectorAll('pre');
        if (!columns.length || Array.from(columns, pre => pre.textContent).join('') !== table.textContent) continue;
        wrapper.replaceWith(...columns);
    }
    for (const pre of content.querySelectorAll('pre')) {
        if (!content.contains(pre)) continue;
        const code = pre.querySelector(':scope > code');
        // Some highlighters put popovers inside source lines and diagnostic rows
        // between them. Keep these annotations after the example, not in its text.
        if (code?.querySelector(':scope > span.line')) {
            const notes = code.querySelectorAll(':scope > span.line :is(pre,code:only-child), :scope > div:not(.line)');
            const annotations = inert.createElement('pre');
            for (const note of notes) {
                if (!code.contains(note)) continue; // Already moved with its parent.
                if (note.localName === 'code') {
                    // An inline hint precedes the actual token in the same source span.
                    const token = note.parentElement.nextSibling;
                    if (token?.nodeType !== Node.TEXT_NODE || !token.data.trim()) continue;
                }
                annotations.append(note.textContent, '\n');
                // A diagnostic row sometimes supplies the only break between lines.
                if (note.parentElement === code && note.previousSibling?.matches?.('span.line') && note.nextSibling?.matches?.('span.line')) {
                    note.replaceWith('\n');
                } else {
                    note.remove();
                }
            }
            if (annotations.hasChildNodes()) {
                const label = inert.createElement('p');
                label.textContent = 'Code annotations:';
                pre.after(label, annotations);
            }
        }
        const language = pre.dataset.language || pre.getAttribute('language') ||
            code?.dataset.language || code?.getAttribute('language') ||
            pre.closest('[class*="brush:"]')?.getAttribute('class')?.match(/\bbrush:\s*([\w+.-]+)/)?.[1];
        if (language && /^[\w+.-]{1,35}$/.test(language)) pre.classList.add('language-' + language);
    }
    for (const box of content.querySelectorAll('aside[aria-label],[data-callout-type],[role="alert"],[role="note"]')) {
        const label = (box.dataset.calloutType || box.getAttribute('aria-label') || '').trim().toUpperCase();
        if (!/^(DANGER|TIP|CAUTION|WARNING|NOTE|INFO|IMPORTANT)$/.test(label)) continue;
        if (box.textContent.trimStart().toUpperCase().startsWith(label + ':')) continue;
        const marker = inert.createElement('strong');
        marker.textContent = label + ':';
        box.prepend(marker, ' ');
    }
    const html = content.innerHTML;
    if (html.length > maxUnits) return {tooLarge: 'markup'};
    const text = content.textContent;
    const headingOnly = view === 'section' && text.trim() === selected.textContent.trim() && !content.querySelector('img,video');
    return {kind: 'structured', html, text, frames, headingOnly};
}
