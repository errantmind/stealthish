// Registered as an isolated-world Playwright selector. Resolve the actual observed
// node, never a new node which happens to occupy the same position.
(() => {
    const resolve = (root, ref) => {
        const state = globalThis[Symbol.for('document-observations')];
        if (!state || !ref.startsWith(state.generation + '.d')) return;
        const node = state.nodes[Number(ref.slice(state.generation.length + 2))]?.deref();
        if (!node?.isConnected || node.ownerDocument !== document) return;
        if (root === document || root.contains(node)) return node;
    };
    return {
        query: resolve,
        queryAll(root, ref) {
            const node = resolve(root, ref);
            return node ? [node] : [];
        },
    };
})()
