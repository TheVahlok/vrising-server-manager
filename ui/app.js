'use strict';
const byId = id => document.getElementById(id);
let selected = null;
let servers = [];
let currentTab = 'general';
let mode = 'create';
let generation = 0;
let refreshSequence = 0;
let renderedServers = '';

let requestId = 0;
const pending = new Map();
window.receiveDesktopReply = ({id, result, error}) => {
    const call = pending.get(id);
    if (!call) return;
    pending.delete(id);
    clearTimeout(call.timeout);
    if (error) call.reject(new Error(error));
    else call.resolve(result);
};

function api(path, data) {
    return new Promise((resolve, reject) => {
        const id = ++requestId;
        const timeout = setTimeout(() => {
            pending.delete(id);
            reject(new Error('El gestor no respondió a tiempo.'));
        }, (path === 'pick-folder' || path === 'updates/install') ? 600_000 : 30_000);
        pending.set(id, {resolve, reject, timeout});
        try {
            window.ipc.postMessage(JSON.stringify({id, path, data}));
        } catch (error) {
            clearTimeout(timeout);
            pending.delete(id);
            reject(error);
        }
    });
}

function notice(message, error = false) {
    const node = byId('notice');
    node.textContent = message;
    node.hidden = !message;
    node.classList.toggle('error', error);
}

function copyStatus(id, message, error = false) {
    const status = byId(id);
    status.textContent = message;
    status.hidden = !message;
    status.classList.toggle('error', error);
}

function updatePasswordControls(hide = false) {
    const field = byId('host-password');
    if (hide || !field.value) field.type = 'password';
    const toggle = byId('password-toggle');
    toggle.disabled = byId('password-copy').disabled = !field.value;
    toggle.textContent = field.type === 'password' ? 'Mostrar' : 'Ocultar';
    copyStatus('password-status', '');
}

const serverStates = {
    ready: ['Activo · Listo para jugar', 'running'],
    loading: ['Cargando mundo…', 'waiting'],
    unconfirmed: ['Activo · Carga sin confirmar', 'waiting'],
    external: ['Activo fuera del gestor', 'waiting'],
    unknown: ['Estado sin confirmar', 'waiting'],
    interrupted: ['Se detuvo inesperadamente', 'interrupted'],
    stopped: ['Detenido', ''],
    uninstalled: ['Pendiente de instalación', ''],
};

function serverState(server) {
    return server.job ? [server.job, 'waiting'] : serverStates[server.state] || serverStates.unknown;
}

function renderOverview() {
    byId('count').textContent = servers.length;
    const list = byId('servers');
    const signature = JSON.stringify([selected, servers.map(server => [server.id, server.name, serverState(server)])]);
    if (signature !== renderedServers) {
        renderedServers = signature;
        list.replaceChildren(...servers.map(server => {
            const button = document.createElement('button');
            button.type = 'button';
            button.setAttribute('aria-current', String(server.id === selected));
            const status = document.createElement('small');
            const [label, tone] = serverState(server);
            status.textContent = label;
            status.dataset.tone = tone;
            button.append(document.createTextNode(server.name), status);
            button.addEventListener('click', () => select(server.id));
            return button;
        }));
    }
    const server = servers.find(item => item.id === selected);
    byId('welcome').hidden = !!server;
    byId('detail').hidden = !server;
    if (!server) return;
    byId('name').textContent = server.name;
    byId('address').textContent = 'Juego UDP ' + (server.port ?? '—') + ' · Consulta UDP ' + (server.query ?? '—');
    const [label, tone] = serverState(server);
    const status = byId('status');
    if (status.textContent !== label) status.textContent = label;
    status.dataset.tone = tone;
    byId('root').textContent = server.root;
    byId('data').textContent = server.data;
    byId('install').hidden = !server.managed;
    byId('install').textContent = server.installed ? 'Actualizar con SteamCMD' : 'Instalar con SteamCMD';
    const unavailable = !!server.job || server.running || ['external', 'unknown'].includes(server.state);
    byId('install').disabled = unavailable;
    byId('start').disabled = unavailable || !server.installed;
    byId('stop').disabled = byId('restart').disabled = !!server.job || !server.running;
    byId('backup').disabled = unavailable;
    byId('job').textContent = server.message || '';
    byId('job').hidden = !byId('job').textContent;
    renderItemAvailability();
    renderTeleport();
}

async function refresh() {
    const request = ++refreshSequence;
    const result = await api('servers');
    if (request !== refreshSequence) return;
    servers = result;
    renderOverview();
}

async function select(id) {
    selected = id;
    const request = ++generation;
    resetPlayers();
    notice('');
    renderOverview();
    byId('tabs').hidden = true;
    for (const tab of document.querySelectorAll('.tab')) tab.hidden = true;
    try {
        const details = await api('servers/' + id + '/details');
        if (request !== generation) return;
        const form = byId('general');
        const host = details.host;
        for (const key of ['Name', 'Password', 'Port', 'QueryPort', 'MaxConnectedUsers']) {
            form.elements.namedItem(key).value = host[key] ?? '';
        }
        updatePasswordControls(true);
        for (const key of ['ListOnSteam', 'ListOnEOS']) {
            form.elements.namedItem(key).checked = !!host[key];
        }
        const presets = form.elements.namedItem('GameSettingsPreset');
        const configured = host.GameSettingsPreset || '';
        const options = new Set(['', 'StandardPvE', 'StandardPvP', ...details.presets, configured]);
        presets.replaceChildren(...[...options].map(value => new Option(value || 'Personalizado', value)));
        presets.value = configured;
        loadWorldSettings(id, details);
        byId('tabs').hidden = false;
        showTab(currentTab);
    } catch (error) {
        if (request === generation) notice(error.message, true);
    }
}

function showTab(tab) {
    if (tab !== 'general') updatePasswordControls(true);
    currentTab = tab;
    for (const button of byId('tabs').querySelectorAll('button')) button.setAttribute('aria-current', String(button.dataset.tab === tab));
    for (const section of document.querySelectorAll('.tab')) section.hidden = section.id !== tab;
    if (tab === 'logs') loadLog();
    if (tab === 'players') loadPlayers();
}

async function loadLog() {
    const id = selected;
    const type = byId('log-type').value;
    try {
        const result = await api('servers/' + id + '/' + type);
        if (id !== selected || type !== byId('log-type').value) return;
        const log = byId('log');
        log.textContent = result.log || 'Todavía no hay registros.';
        log.scrollTop = log.scrollHeight;
    } catch (error) { notice(error.message, true); }
}

function openDialog(operation) {
    mode = operation;
    const form = byId('server-form');
    form.reset();
    const importing = operation === 'import';
    byId('dialog-title').textContent = importing ? 'Importar instalación existente' : 'Crear servidor';
    byId('create-field').hidden = importing;
    byId('import-fields').hidden = !importing;
    form.elements.name.required = !importing;
    form.elements.root.required = importing;
    byId('dialog-error').hidden = true;
    byId('dialog').showModal();
}

async function save(payload) {
    const id = selected;
    try {
        const result = await api('servers/' + id + '/save', payload);
        if (selected === id) {
            if (payload.kind === 'host') {
                const details = await api('servers/' + id + '/details');
                if (selected === id) loadWorldSettings(id, details);
            }
            if (selected === id) notice(result.message);
        }
        await refresh();
    } catch (error) { notice(error.message, true); }
}

byId('server-form').addEventListener('submit', async event => {
    event.preventDefault();
    const button = event.submitter || event.currentTarget.querySelector("button[type=submit]");
    button.disabled = true;
    try {
        const result = await api(mode, Object.fromEntries(new FormData(event.currentTarget)));
        byId('dialog').close();
        await refresh();
        await select(result.id);
    } catch (error) {
        byId('dialog-error').textContent = error.message;
        byId('dialog-error').hidden = false;
    } finally { button.disabled = false; }
});

byId('new').onclick = byId('welcome-new').onclick = () => openDialog('create');
byId('import').onclick = () => openDialog('import');
byId('cancel').onclick = () => byId('dialog').close();
for (const button of document.querySelectorAll('[data-folder]')) {
    button.onclick = async () => {
        try {
            const path = await api('pick-folder');
            if (path) byId('server-form').elements.namedItem(button.dataset.folder).value = path;
        } catch (error) {
            byId('dialog-error').textContent = error.message;
            byId('dialog-error').hidden = false;
        }
    };
}
byId('refresh-log').onclick = byId('log-type').onchange = loadLog;
for (const button of byId('tabs').querySelectorAll('button')) button.onclick = () => showTab(button.dataset.tab);
byId('open-backups').onclick = async () => {
    const button = byId('open-backups');
    const instance = generation;
    button.disabled = true;
    try {
        await api('servers/' + selected + '/open-backups', {});
    } catch (error) {
        if (instance === generation) notice(error.message, true);
    } finally {
        button.disabled = false;
    }
};
for (const button of document.querySelectorAll('[data-op]')) {
    button.onclick = async () => {
        button.disabled = true;
        try {
            const operation = button.dataset.op;
            await api('servers/' + selected + '/action', {operation});
            await refresh();
            if (operation === 'install') {
                byId('log-type').value = 'steam-log';
                showTab('logs');
            }
        } catch (error) { notice(error.message, true); await refresh().catch(() => {}); }
    };
}
byId('general').onsubmit = event => {
    event.preventDefault();
    const form = event.currentTarget;
    const value = Object.fromEntries(new FormData(form));
    for (const key of ['Port', 'QueryPort', 'MaxConnectedUsers']) value[key] = Number(value[key]);
    for (const key of ['ListOnSteam', 'ListOnEOS']) value[key] = form.elements.namedItem(key).checked;
    save({kind: 'host', value});
};
byId('host-password').oninput = () => updatePasswordControls();
byId('password-toggle').onclick = () => {
    const field = byId('host-password');
    field.type = field.type === 'password' ? 'text' : 'password';
    updatePasswordControls();
};
byId('password-copy').onclick = async () => {
    const field = byId('host-password');
    const instance = generation;
    try {
        await navigator.clipboard.writeText(field.value);
        if (instance === generation && currentTab === 'general') copyStatus('password-status', 'Contraseña copiada.');
    } catch {
        if (instance === generation && currentTab === 'general') copyStatus('password-status', 'No se pudo copiar la contraseña.', true);
    }
};
initPlayers();
initTeleport();
refresh().then(async () => {
    if (servers.length) await select(servers[0].id);
    const result = await api('updates/started');
    if (result === 'updated') notice('El gestor se actualizó correctamente.');
    if (result === 'recovered') notice('No se pudo completar la actualización. Podés seguir usando la versión anterior.', true);
}).catch(error => notice(error.message, true));
setInterval(() => refresh().then(() => {
    if (currentTab === 'logs' && selected) loadLog();
}).catch(() => {}), 3000);

const updateDialog = byId('update-dialog');
const updateStatus = byId('update-status');
const checkUpdate = byId('updates-check');
const installUpdate = byId('updates-install');
const closeUpdate = byId('updates-close');
const updateProgress = byId('updates-progress');

byId('updates-open').onclick = async () => {
    updateDialog.showModal();
    try {
        const version = await api('updates/version');
        byId('update-current').textContent = 'Versión instalada · ' + version;
    } catch (error) { updateStatus.textContent = error.message; }
    if (!checkUpdate.disabled) checkUpdate.click();
};
closeUpdate.onclick = () => updateDialog.close();
updateDialog.addEventListener('cancel', event => {
    if (closeUpdate.disabled) event.preventDefault();
});
checkUpdate.onclick = async () => {
    checkUpdate.disabled = true;
    installUpdate.hidden = true;
    updateStatus.textContent = 'Consultando GitHub Releases…';
    try {
        const {update} = await api('updates/check');
        updateStatus.textContent = update
            ? 'Disponible ' + update.tag + '. El gestor se abrirá de nuevo al terminar.'
            : 'Tenés la última versión estable.';
        installUpdate.hidden = !update;
    } catch (error) { updateStatus.textContent = error.message; }
    finally { checkUpdate.disabled = false; }
};

function showUpdateVerification() {
    updateStatus.textContent = 'Verificando y preparando la actualización…';
}

installUpdate.onclick = async () => {
    installUpdate.disabled = checkUpdate.disabled = closeUpdate.disabled = true;
    updateProgress.hidden = false;
    updateStatus.textContent = 'Descargando actualización…';
    try {
        await api('updates/install');
        updateStatus.textContent = 'Instalando y reiniciando el gestor…';
    } catch (error) {
        updateStatus.textContent = error.message;
        updateProgress.hidden = true;
        installUpdate.disabled = checkUpdate.disabled = closeUpdate.disabled = false;
    }
};
