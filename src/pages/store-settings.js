async ({ids, init, version, source}) => {
    const send = msg => chrome.runtime.sendMessage(msg);
    if (init) {
        await send({what: 'applyRulesets', enabledRulesets: ids});
        await send({what: 'setDefaultFilteringMode', level: 2});
        for (const what of ['setAutoReload', 'setShowBlockedCount', 'setStrictBlockMode', 'setPopupBlockMode']) await send({what, state: true});
    }
    const manifest = chrome.runtime.getManifest();
    const [config, options, active, permissions, imported] = await Promise.all([
        send({what: 'getCurrentConfig'}), send({what: 'getOptionsPageData'}), chrome.declarativeNetRequest.getEnabledRulesets(),
        chrome.permissions.getAll(), send({what: 'getImportedLists'})
    ]);
    return manifest.version === version && manifest.update_url === source && !config.developerMode &&
        options.defaultFilteringMode === 2 && options.hasOmnipotence === true &&
        ['autoReload','showBlockedCount','strictBlockMode','popupBlockMode'].every(k => options[k] === true) &&
        active.length === ids.length && ids.every(id => active.includes(id)) &&
        permissions.origins.includes('<all_urls>') && Array.isArray(imported) && !imported.length;
}
