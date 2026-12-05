id => {
    const tables = document.querySelector('policy-app')?.shadowRoot?.querySelectorAll('policy-table');
    const group = Array.from(tables || [], t => t.dataModel).find(g => g?.id === 'chrome');
    if (!group) return null;
    const read = name => {
        const entry = group.policies.find(p => p.name === name);
        if (entry?.error) throw Error('Invalid Chrome policy');
        return entry?.ignored ? undefined : entry?.value;
    };
    const settings = read('ExtensionSettings') || {}, entry = settings[id] || {};
    return {
        mode: entry.installation_mode, source: entry.update_url, base: settings['*']?.installation_mode,
        forced: (read('ExtensionInstallForcelist') || []).find(v => v.split(';')[0] === id),
        allow: (read('ExtensionInstallAllowlist') || []).includes(id), block: read('ExtensionInstallBlocklist') || []
    };
}
