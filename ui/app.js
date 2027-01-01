'use strict';
let selected = null;
let servers = [];
let currentTab = 'overview';
let mode = 'create';
let generation = 0;
let refreshSequence = 0;
let initializedDetailsFor = null;
const detailsEpochs = new Map();
const pendingDetailsRefresh = new Set();
const detailsLoops = new Map();
let createNoticeFor = null;
let renderedServers = '';
let generalSnapshot = '';
let updateAvailable = false;
let requestId = 0;
const pending = new Map();
window.receiveDesktopReply = ({id, result, error, attention, error_kind}) => {
    const call = pending.get(id);
    if (!call) return;
    pending.delete(id);
    clearTimeout(call.timeout);
    if (error) {
        const failure = new Error(error);
        failure.attention = attention;
        failure.errorKind = error_kind;
        call.reject(failure);
    } else call.resolve(result);
};

function api(path, data) {
    return new Promise((resolve, reject) => {
        const id = ++requestId;
        const timeout = setTimeout(() => {
            pending.delete(id);
            reject(new Error('El gestor no respondió a tiempo.'));
        // Recursive deletion can take longer than a normal IPC call; never time out at 30s into a resend.
        }, (path === 'pick-folder' || path === 'pick-file' || path === 'updates/install') ? 600_000 : ((path.endsWith('/delete') || path.endsWith('/move')) ? 900_000 : (path.endsWith('/network-check') ? 60_000 : 30_000)));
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

const NOTICE_TIMEOUT_MS = 5000;
let noticeTimer = null;

function notice(message, kind = 'info') {
    if (noticeTimer !== null) {
        clearTimeout(noticeTimer);
        noticeTimer = null;
    }
    const node = byId('notice');
    node.textContent = message;
    node.hidden = !message;
    node.dataset.kind = kind;
    node.dataset.errorKind = '';
    node.classList.toggle('error', kind === 'error' || kind === 'warning');
    if (message && kind === 'success') {
        const timer = setTimeout(() => {
            if (noticeTimer !== timer) return;
            noticeTimer = null;
            node.textContent = '';
            node.hidden = true;
        }, NOTICE_TIMEOUT_MS);
        noticeTimer = timer;
    }
}

function apiErrorKind(error) {
    return error?.attention === false ? 'warning' : 'error';
}

function noticeError(error) {
    notice(error?.message || 'Error inesperado.', apiErrorKind(error));
    byId('notice').dataset.errorKind = error?.errorKind || '';
}

function serverMessageTone(server) {
    return ['success', 'warning', 'error'].includes(server?.messageKind) ? server.messageKind : 'info';
}

function copyStatus(id, message, error = false) {
    const status = byId(id);
    status.textContent = message;
    status.hidden = !message;
    status.classList.toggle('error', error === true || error === 'error');
    status.classList.toggle('warning', error === 'warning');
}

function copyError(id, error) {
    copyStatus(id, error?.message || 'Error inesperado.', apiErrorKind(error));
}

function updatePasswordControls(hide = false) {
    const field = byId('host-password');
    if (hide || !field.value) field.type = 'password';
    const toggle = byId('password-toggle');
    toggle.disabled = byId('password-copy').disabled = !field.value;
    toggle.textContent = field.type === 'password' ? 'Mostrar' : 'Ocultar';
    copyStatus('password-status', '');
    const ovCopy = byId('ov-copy-password');
    if (ovCopy) {
        ovCopy.disabled = !field.value;
        ovCopy.hidden = !field.value;
    }
}

const serverStates = {
    ready: ['Activo · Listo para jugar', 'running'],
    running: ['Activo · Listo para jugar', 'running'],
    loading: ['Cargando mundo…', 'waiting'],
    unconfirmed: ['Activo · Carga sin confirmar', 'waiting'],
    external: ['Activo fuera del gestor', 'waiting'],
    unknown: ['Estado sin confirmar', 'waiting'],
    interrupted: ['Se detuvo inesperadamente', 'interrupted'],
    stopped: ['Detenido', ''],
    uninstalled: ['Pendiente de instalación', ''],
};

function serverState(server) {
    if (server.job) return [server.job, 'waiting'];
    if (server.setupPending) return ['Preparación inicial pendiente', 'interrupted'];
    return serverStates[server.state] || serverStates.unknown;
}

function presetLabel(server) {
    return server.preset || 'Personalizado';
}

function formatBackupDate(ms) {
    if (!ms) return 'Sin respaldos todavía';
    try {
        return new Intl.DateTimeFormat('es-AR', {
            day: '2-digit', month: '2-digit', hour: '2-digit', minute: '2-digit', hour12: false,
        }).format(new Date(Number(ms)));
    } catch {
        return new Date(Number(ms)).toLocaleString();
    }
}

function readGeneralSnapshot() {
    const form = byId('general');
    const parts = ['Name', 'Password', 'Port', 'QueryPort', 'MaxConnectedUsers', 'GameSettingsPreset']
        .map(key => String(form.elements.namedItem(key).value ?? ''));
    for (const key of ['ListOnSteam', 'ListOnEOS']) parts.push(form.elements.namedItem(key).checked ? '1' : '0');
    return JSON.stringify(parts);
}

function updateGeneralDirtyIndicator() {
    const tracked = selected !== null && initializedDetailsFor === selected && !!generalSnapshot;
    const dirty = tracked && readGeneralSnapshot() !== generalSnapshot;
    byId('general-dirty-tag').hidden = !dirty;
    byId('general-dirty-label').textContent = dirty ? 'Tenés cambios sin guardar' : 'Sin cambios pendientes';
    const tabButton = byId('tabs').querySelector('button[data-tab="general"]');
    if (tabButton) tabButton.classList.toggle('has-dirty', dirty);
}

function closeInstanceMenu() {
    const menu = byId('instance-menu');
    if (!menu.hidden) {
        menu.hidden = true;
        byId('menu-more').setAttribute('aria-expanded', 'false');
    }
}

function renderServerSwitch() {
    const list = byId('servers');
    const signature = JSON.stringify([selected, servers.map(server => [server.id, server.name, serverState(server)])]);
    if (signature === renderedServers) return;
    renderedServers = signature;
    const activeId = document.activeElement && list.contains(document.activeElement)
        ? document.activeElement.dataset.serverId : null;
    list.replaceChildren(...servers.map(server => {
        const button = document.createElement('button');
        button.type = 'button';
        button.dataset.serverId = String(server.id);
        button.setAttribute('aria-current', String(server.id === selected));
        const [label, tone] = serverState(server);
        button.title = server.name + ' — ' + label;
        button.setAttribute('aria-label', server.name + ' — ' + label);
        const dot = document.createElement('span');
        dot.className = 'ss-dot';
        dot.dataset.tone = tone;
        dot.setAttribute('aria-hidden', 'true');
        const name = document.createElement('span');
        name.className = 'ss-name';
        name.textContent = server.name;
        button.append(dot, name);
        button.addEventListener('click', () => select(server.id));
        return button;
    }));
    if (activeId) {
        const next = [...list.querySelectorAll('button')].find(b => b.dataset.serverId === activeId);
        if (next) next.focus({preventScroll: true});
    }
}

function renderOverview() {
    byId('count').textContent = servers.length;
    renderServerSwitch();
    const server = servers.find(item => item.id === selected);
    byId('welcome').hidden = !!server;
    byId('detail').hidden = !server;
    if (!server) return;

    byId('name').textContent = server.name;
    byId('address').textContent = 'Juego UDP ' + (server.port ?? '—') + ' · Consulta UDP ' + (server.query ?? '—');
    byId('stage-eyebrow').textContent = (server.managed ? 'Servidor gestionado' : 'Instalación importada') + ' · ' + presetLabel(server);
    const img = byId('stage-img');
    if (img) img.classList.toggle('dimmed', !server.running);

    const [label, tone] = serverState(server);
    const status = byId('status');
    if (status.textContent !== label) status.textContent = label;
    status.dataset.tone = tone;

    byId('root').textContent = server.root;
    byId('data').textContent = server.data;

    byId('install').hidden = !server.managed;
    byId('install').textContent = server.setupPending
        ? 'Reintentar instalación con SteamCMD'
        : (server.installed ? 'Actualizar con SteamCMD' : 'Instalar con SteamCMD');
    const unavailable = !!server.job || server.running || ['external', 'unknown'].includes(server.state);
    byId('install').disabled = unavailable;
    byId('start').disabled = unavailable || !server.installed || server.setupPending;
    byId('stop').disabled = byId('restart').disabled = !!server.job || !server.running;
    byId('start').hidden = !!server.running;
    byId('stop').hidden = !server.running;

    // Explicación al pasar el mouse por acciones principales deshabilitadas.
    byId('start').title = server.setupPending
        ? 'La preparación inicial todavía no terminó.'
        : !server.installed ? 'Instalá el servidor con SteamCMD antes de iniciar.'
        : server.job ? 'Esperá a que termine la operación en curso.'
        : ['external', 'unknown'].includes(server.state) ? 'La instancia está activa fuera del gestor o su estado no está confirmado.'
        : server.running ? 'El servidor ya está activo.' : 'Iniciar el servidor';
    byId('stop').title = !server.running ? 'El servidor está detenido.' : server.job ? 'Esperá a que termine la operación en curso.' : 'Solicitar apagado normal';
    byId('restart').title = !server.running ? 'Iniciá el servidor para poder reiniciarlo.' : server.job ? 'Esperá a que termine la operación en curso.' : 'Reiniciar servidor (aplica los ajustes guardados)';

    byId('backup').disabled = unavailable;
    byId('delete-server').disabled = unavailable || deleteBusy;
    byId('move-server').disabled = unavailable || moveBusy || deleteBusy;

    renderJobBanner(server);

    // Bloque de estado y conexión del Resumen
    const banner = byId('ov-conn-banner');
    const lastLabel = formatBackupDate(server.lastBackupMs);
    const count = server.backupCount ?? 0;
    if (server.job) {
        banner.className = 'banner';
        byId('ov-conn-title').textContent = 'Trabajando en segundo plano';
        byId('ov-conn-text').textContent = server.job + '. Podés seguir usando el panel y editar la configuración; te avisamos al terminar.';
        byId('ov-status-sub').textContent = 'Operación en curso · no cierres la preparación a medias.';
    } else if (server.setupPending) {
        banner.className = 'banner warn';
        byId('ov-conn-title').textContent = 'Preparación inicial pendiente';
        byId('ov-conn-text').textContent = server.messageKind === 'error'
            ? (server.message || 'La preparación se interrumpió. Reintentá desde Archivos del juego: continúa donde quedó y no borra tu partida.')
            : 'La preparación inicial todavía no terminó. Reintentá la instalación con SteamCMD en Archivos del juego.';
        byId('ov-status-sub').textContent = 'La configuración general se puede editar y guardar mientras tanto.';
    } else if (server.state === 'ready' || server.state === 'running') {
        banner.className = 'banner ok';
        byId('ov-conn-title').textContent = 'Servidor activo y listo para jugar';
        byId('ov-conn-text').textContent = 'Los jugadores de tu red entran con la IP de este equipo en el puerto UDP ' + (server.port ?? '—') + '. Para acceso desde Internet configurá reenvío de puertos o un túnel en Red y túnel.';
        byId('ov-status-sub').textContent = 'Activo desde el gestor · Preset ' + presetLabel(server);
    } else if (server.state === 'loading' || server.state === 'unconfirmed') {
        banner.className = 'banner warn';
        byId('ov-conn-title').textContent = label;
        byId('ov-conn-text').textContent = 'El proceso está levantando el mundo. Reglas del mundo y los botones se actualizan solos cuando confirme el inicio.';
        byId('ov-status-sub').textContent = 'Iniciando mundo';
    } else if (server.state === 'external' || server.state === 'unknown') {
        banner.className = 'banner warn';
        byId('ov-conn-title').textContent = label;
        byId('ov-conn-text').textContent = 'Hay un proceso del servidor corriendo que no arrancó desde este panel. Para iniciarlo desde acá, cerrá primero esa instancia.';
        byId('ov-status-sub').textContent = 'Estado externo';
    } else {
        banner.className = 'banner';
        byId('ov-conn-title').textContent = server.installed ? 'Servidor detenido, listo para iniciar' : 'Servidor pendiente de instalación';
        byId('ov-conn-text').textContent = server.installed
            ? 'Podés editar la configuración, ajustar reglas del mundo o crear un respaldo antes de iniciar.'
            : 'La instalación todavía no está en disco; preparala con SteamCMD desde Archivos del juego.';
        byId('ov-status-sub').textContent = (server.managed ? 'Gestionado por SteamCMD' : 'Instalación importada') + ' · Preset ' + presetLabel(server);
    }

    // Franja de trabajo activo visible desde cualquier pestaña
    const live = byId('job-live');
    live.hidden = !server.job;
    if (server.job) {
        const text = server.name + ' · ' + server.job;
        if (byId('job-live-text').textContent !== text) byId('job-live-text').textContent = text;
    }

    byId('fact-origin').textContent = server.managed ? 'Gestionado' : 'Importado';
    byId('fact-port').textContent = 'UDP ' + (server.port ?? '—');
    byId('fact-query').textContent = 'UDP ' + (server.query ?? '—');
    byId('fact-max').textContent = server.maxPlayers != null ? String(server.maxPlayers) : '—';
    byId('fact-last-backup').textContent = formatBackupDate(server.lastBackupMs);
    byId('fact-backup-count').textContent = String(count);
    byId('backup-summary').textContent = (unavailable
        ? 'Disponible con el servidor detenido y sin tareas. Último: '
        : 'Copia completa de partida y configuración. Último: ') + lastLabel + (count ? ' (' + count + ' guardados)' : '');
    byId('install-note').textContent = !server.managed
        ? 'Instalación importada: conserva su método de actualización original. Al abrir Dar objetos o Teletransportar se prepara el complemento automáticamente si falta.'
        : server.setupPending
            ? 'La preparación inicial no terminó. Reintentá con SteamCMD; los pasos completados no se vuelven a hacer.'
            : server.installed
                ? 'Actualización opcional con SteamCMD (con la instancia detenida). La partida y los archivos de configuración no se borran.'
                : 'Descarga e instala V Rising Dedicated Server, BepInEx y el complemento de jugadores.';
    const ovCopy = byId('ov-copy-password');
    const hasPassword = !!byId('host-password').value;
    ovCopy.disabled = !hasPassword;
    ovCopy.hidden = !hasPassword;

    // Sincronizar ítems del menú ⋯ con los botones reales ya bindeados.
    for (const [menuId, targetId] of [
        ['mi-install', 'install'], ['mi-restart', 'restart'], ['mi-backup', 'backup'],
        ['mi-open-backups', 'open-backups'], ['mi-move', 'move-server'], ['mi-delete', 'delete-server'],
    ]) {
        const item = byId(menuId);
        const target = byId(targetId);
        item.disabled = target.disabled;
        item.hidden = target.hidden;
        if (menuId === 'mi-install') item.textContent = target.textContent;
    }
    renderAutoShutdown(server);
    renderItemAvailability();
    renderTeleport();
}

let jobBannerKey = null;
let jobBannerTimer = null;
const hiddenJobSeqs = new Map();

function renderJobBanner(server) {
    const node = byId('job');
    let text = server.message || '';
    let kind = text ? serverMessageTone(server) : 'info';
    let key = text ? 'msg:' + server.id + ':' + server.messageSeq : '';
    if (!text && server.setupPending && !server.job) {
        text = 'La preparación inicial no terminó. Reintentá la instalación desde Archivos del juego y revisá Registros → SteamCMD.';
        kind = 'warning';
        key = 'hint:' + server.id;
    }
    if (kind === 'success' && text && hiddenJobSeqs.get(server.id) === server.messageSeq) text = '';
    if (key === jobBannerKey) return;

    if (jobBannerTimer !== null) {
        clearTimeout(jobBannerTimer);
        jobBannerTimer = null;
    }
    jobBannerKey = key;
    node.textContent = text;
    node.hidden = !text;
    node.dataset.kind = kind;
    node.classList.toggle('error', kind === 'error' || kind === 'warning');
    if (text && kind === 'success') {
        const id = server.id;
        const seq = server.messageSeq;
        const timer = setTimeout(() => {
            if (jobBannerTimer !== timer || jobBannerKey !== key) return;
            jobBannerTimer = null;
            hiddenJobSeqs.set(id, seq);
            node.textContent = '';
            node.hidden = true;
        }, NOTICE_TIMEOUT_MS);
        jobBannerTimer = timer;
    }
}

async function refresh() {
    const request = ++refreshSequence;
    const result = await api('servers');
    if (request !== refreshSequence) return;
    const previousSteam = new Map(servers.map(server => [server.id, !!server.steamJob]));
    servers = result;
    renderOverview();
    for (const server of result) {
        const wasSteam = previousSteam.get(server.id);
        if (wasSteam !== undefined && wasSteam !== !!server.steamJob) {
            detailsEpochs.set(server.id, (detailsEpochs.get(server.id) || 0) + 1);
            if (wasSteam && !server.steamJob) pendingDetailsRefresh.add(server.id);
        }
    }
    if (createNoticeFor !== null) {
        const tracked = result.find(entry => entry.id === createNoticeFor);
        if (!tracked || !tracked.job) {
            createNoticeFor = null;
            if (tracked) {
                if (tracked.message) notice(tracked.message, serverMessageTone(tracked));
                else if (tracked.setupPending) notice('La preparación inicial no terminó. Usá Reintentar instalación con SteamCMD.', 'warning');
                else notice('Servidor listo: instalación y complementos preparados.', 'success');
            }
        }
    }
    if (selected !== null && pendingDetailsRefresh.has(selected)) {
        scheduleDetailsRefresh(selected);
    }
}

function applyDetails(id, details, preserveDrafts = false) {
    const form = byId('general');
    const host = details.host;
    const presets = form.elements.namedItem('GameSettingsPreset');
    const currentChoice = presets.value;
    if (!preserveDrafts) {
        for (const key of ['Name', 'Password', 'Port', 'QueryPort', 'MaxConnectedUsers']) {
            form.elements.namedItem(key).value = host[key] ?? '';
        }
        updatePasswordControls(true);
        for (const key of ['ListOnSteam', 'ListOnEOS']) {
            form.elements.namedItem(key).checked = !!host[key];
        }
    }
    const configured = host.GameSettingsPreset || '';
    const options = new Set(['', 'StandardPvE', 'StandardPvP', ...details.presets, configured]);
    if (preserveDrafts) options.add(currentChoice);
    presets.replaceChildren(...[...options].map(value => new Option(value || 'Personalizado', value)));
    presets.value = preserveDrafts ? currentChoice : configured;
    if (!preserveDrafts) generalSnapshot = readGeneralSnapshot();
    loadWorldSettings(id, details, preserveDrafts);
    byId('tabs').hidden = false;
    updateGeneralDirtyIndicator();
}

function scheduleDetailsRefresh(id) {
    pendingDetailsRefresh.add(id);
    const running = detailsLoops.get(id);
    if (running) return running;
    const loop = drainDetailsRefresh(id)
        .catch(() => {})
        .finally(() => detailsLoops.delete(id));
    detailsLoops.set(id, loop);
    return loop;
}

async function drainDetailsRefresh(id) {
    while (pendingDetailsRefresh.has(id) && selected === id) {
        const server = servers.find(entry => entry.id === id);
        if (!server || server.job || initializedDetailsFor !== id || worldView?.id !== id || worldView?.saving) return;
        const epoch = detailsEpochs.get(id) || 0;
        const instance = generation;
        let details;
        try {
            details = await api('servers/' + id + '/details');
        } catch {
            // Keep pendingDetailsRefresh so the next poll retries the fetch.
            return;
        }
        if (selected !== id || instance !== generation || !pendingDetailsRefresh.has(id)) return;
        const current = servers.find(entry => entry.id === id);
        if (!current || current.job || initializedDetailsFor !== id || worldView?.id !== id || worldView?.saving) return;
        if (epoch !== (detailsEpochs.get(id) || 0)) continue;
        applyDetails(id, details, true);
        pendingDetailsRefresh.delete(id);
    }
}


async function select(id) {
    selected = id;
    resetNetworkPanel();
    asFormLoadedFor = null;
    closeInstanceMenu();
    const request = ++generation;
    initializedDetailsFor = null;
    generalSnapshot = '';
    updateGeneralDirtyIndicator();
    if (createNoticeFor !== null && createNoticeFor !== id) createNoticeFor = null;
    resetPlayers();
    notice('');
    renderOverview();
    byId('tabs').hidden = true;
    for (const section of document.querySelectorAll('.tab')) section.hidden = true;
    try {
        let details = null;
        for (let attempt = 0; ; attempt++) {
            const epoch = detailsEpochs.get(id) || 0;
            details = await api('servers/' + id + '/details');
            if (request !== generation || selected !== id) return;
            if (epoch === (detailsEpochs.get(id) || 0) || attempt >= 3) break;
        }
        initializedDetailsFor = id;
        pendingDetailsRefresh.delete(id);
        applyDetails(id, details);
        showTab(currentTab);
    } catch (error) {
        if (request === generation) noticeError(error);
    }
}

function showTab(tab) {
    if (tab !== 'general') updatePasswordControls(true);
    currentTab = tab;
    closeInstanceMenu();
    for (const button of byId('tabs').querySelectorAll('button')) {
        button.setAttribute('aria-current', String(button.dataset.tab === tab));
    }
    for (const section of document.querySelectorAll('.tab')) section.hidden = section.id !== tab;
    byId('screen').scrollTop = 0;
    if (tab === 'logs') loadLog();
    if (tab === 'players') loadPlayers();
    if (tab === 'network') loadTunnelPanel();
    if (tab === 'overview') renderOverview();
    if (tab === 'general') updateGeneralDirtyIndicator();
}


async function loadLog() {
    const id = selected;
    const type = byId('log-type').value;
    try {
        const result = await api('servers/' + id + '/' + type);
        if (id !== selected || type !== byId('log-type').value) return;
        const log = byId('log');
        const nearBottom = log.scrollHeight - log.scrollTop - log.clientHeight < 60;
        const next = result.log || 'Todavía no hay registros.';
        if (log.textContent !== next) {
            log.textContent = next;
            if (nearBottom) log.scrollTop = log.scrollHeight;
        }
    } catch (error) { noticeError(error); }
}

function openDialog(operation) {
    mode = operation;
    const form = byId('server-form');
    form.reset();
    const importing = operation === 'import';
    byId('dialog-title').textContent = importing ? 'Importar instalación existente' : 'Crear servidor';
    byId('create-field').hidden = importing;
    byId('base-folder-field').hidden = importing;
    byId('create-base-hint').textContent = 'Se crea una subcarpeta propia server-{id} dentro de la carpeta elegida (con el ID que asigna el gestor). Si la dejás vacía se usa la carpeta predeterminada del gestor.';
    byId('import-fields').hidden = !importing;
    form.elements.name.required = !importing;
    form.elements.root.required = importing;
    byId('dialog-error').hidden = true;
    byId('dialog').showModal();
}

async function save(payload) {
    const id = selected;
    const instance = generation;
    try {
        const result = await api('servers/' + id + '/save', payload);
        if (payload.kind === 'host' && servers.some(server => server.id === id)) {
            // Invalidate any details snapshot started before this save so presets/world converge.
            detailsEpochs.set(id, (detailsEpochs.get(id) || 0) + 1);
            scheduleDetailsRefresh(id);
        }
        if (selected === id && instance === generation) {
            notice(result.message, 'success');
        }
        await refresh();
        if (payload.kind === 'host' && selected === id && instance === generation) {
            generalSnapshot = readGeneralSnapshot();
            updateGeneralDirtyIndicator();
        }
    } catch (error) { noticeError(error); }
}

byId('server-form').addEventListener('submit', async event => {
    event.preventDefault();
    const button = event.submitter || event.currentTarget.querySelector('button[type=submit]');
    const submitting = mode;
    button.disabled = true;
    try {
        const result = await api(submitting, Object.fromEntries(new FormData(event.currentTarget)));
        byId('dialog').close();
        if (submitting === 'create') {
            currentTab = 'general';
            byId('log-type').value = 'steam-log';
        }
        await refresh();
        await select(result.id);
        if (submitting === 'create' && selected === result.id) {
            const server = servers.find(entry => entry.id === result.id);
            if (server?.job) {
                createNoticeFor = result.id;
                notice('Servidor creado. Estamos instalando V Rising, BepInEx y el complemento de jugadores en segundo plano; podés editar y guardar la configuración general mientras tanto.', 'info');
            } else {
                notice(server?.message || 'Servidor creado.', server?.message ? serverMessageTone(server) : 'success');
            }
        }
    } catch (error) {
        byId('dialog-error').textContent = error.message;
        byId('dialog-error').hidden = false;
    } finally { button.disabled = false; }
});

byId('new').onclick = byId('welcome-new').onclick = () => openDialog('create');
byId('import').onclick = byId('welcome-import').onclick = () => openDialog('import');
byId('cancel').onclick = () => byId('dialog').close();



for (const button of document.querySelectorAll('[data-folder]')) {
    button.onclick = async () => {
        try {
            const path = await api('pick-folder');
            if (path) {
                const input = byId('server-form').elements.namedItem(button.dataset.folder);
                input.value = path;
                input.dispatchEvent(new Event('input'));
            }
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
        if (instance === generation) noticeError(error);
    } finally {
        button.disabled = false;
        renderOverview();
    }
};
for (const button of document.querySelectorAll('[data-op]')) {
    button.onclick = async () => {
        button.disabled = true;
        closeInstanceMenu();
        try {
            const operation = button.dataset.op;
            await api('servers/' + selected + '/action', {operation});
            await refresh();
            if (operation === 'install') {
                byId('log-type').value = 'steam-log';
                showTab('logs');
            }
        } catch (error) { noticeError(error); await refresh().catch(() => {}); }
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
byId('general').addEventListener('input', updateGeneralDirtyIndicator);
byId('general').addEventListener('change', updateGeneralDirtyIndicator);
byId('host-password').oninput = () => { updatePasswordControls(); updateGeneralDirtyIndicator(); };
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
        if (instance === generation) notice('Contraseña copiada.', 'success');
    } catch {
        if (instance === generation) notice('No se pudo copiar la contraseña.', 'warning');
    }
};
byId('ov-copy-password').onclick = () => byId('password-copy').click();
byId('ov-teleport-map').onclick = () => { if (selected) openTeleport(); };

// Menú ⋯ con proxies a los botones estáticos ya bindeados.
byId('menu-more').onclick = event => {
    event.stopPropagation();
    const menu = byId('instance-menu');
    const next = menu.hidden;
    closeInstanceMenu();
    if (next) {
        menu.hidden = false;
        byId('menu-more').setAttribute('aria-expanded', 'true');
    }
};
byId('instance-menu').addEventListener('click', event => {
    const item = event.target.closest('[data-proxy]');
    if (!item || item.disabled) return;
    const target = byId(item.dataset.proxy);
    closeInstanceMenu();
    if (target && !target.disabled) target.click();
});
document.addEventListener('click', event => {
    if (!event.target.closest('.menu-wrap')) closeInstanceMenu();
    const jump = event.target.closest('[data-jump-tab]');
    if (jump && selected) showTab(jump.dataset.jumpTab);
});
document.addEventListener('keydown', event => {
    if (event.key === 'Escape') closeInstanceMenu();
});
byId('brand-home').onclick = () => { if (selected) showTab('overview'); };

// Controles de ventana sin bordes (tao en Rust)
function applyMaximizedState(maximized) {
    const max = !!maximized;
    document.body.classList.toggle('is-maximized', max);
    byId('win-ico-max').hidden = max;
    byId('win-ico-restore').hidden = !max;
}

byId('win-min').onclick = () => api('window/minimize').catch(() => {});
byId('win-max').onclick = () => api('window/toggle-max')
    .then(result => applyMaximizedState(result?.maximized))
    .catch(() => {});
byId('win-close').onclick = () => api('window/close').catch(() => {});

document.querySelectorAll('[data-drag-region]').forEach(region => {
    region.addEventListener('mousedown', event => {
        if (event.button !== 0) return;
        if (event.target.closest('button, input, select, textarea, a, nav, .no-drag')) return;
        api('window/drag').catch(() => {});
    });
    region.addEventListener('dblclick', event => {
        if (event.target.closest('button, input, select, textarea, a, nav, .no-drag')) return;
        api('window/toggle-max').then(result => applyMaximizedState(result?.maximized)).catch(() => {});
    });
});

document.querySelectorAll('[data-resize]').forEach(edge => {
    edge.addEventListener('mousedown', event => {
        if (event.button !== 0 || document.body.classList.contains('is-maximized')) return;
        event.preventDefault();
        api('window/resize', {dir: edge.dataset.resize}).catch(() => {});
    });
});

let resizeStateTimer = null;
window.addEventListener('resize', () => {
    clearTimeout(resizeStateTimer);
    resizeStateTimer = setTimeout(() => {
        api('window/state').then(result => applyMaximizedState(result?.maximized)).catch(() => {});
    }, 120);
});

initPlayers();
initTeleport();
api('window/state').then(result => applyMaximizedState(result?.maximized)).catch(() => {});
refresh().then(async () => {
    if (servers.length) await select(servers[0].id);
    const result = await api('updates/started');
    if (result === 'updated') notice('El gestor se actualizó correctamente.', 'success');
    if (result === 'recovered') notice('No se pudo completar la actualización. Podés seguir usando la versión anterior.', 'warning');
    api('updates/version').then(version => { byId('fact-version').textContent = version; }).catch(() => {});
}).catch(error => noticeError(error));

// Comprobación en segundo plano (no invasiva): avisa con el punto en Actualizaciones, nunca instala sola.
setTimeout(() => {
    api('updates/check').then(({update}) => {
        if (!updateAvailable) updateAvailable = !!update;
        if (!byId('update-dialog').open) byId('update-badge').hidden = !updateAvailable;
    }).catch(() => {});
}, 5000);

setInterval(() => refresh().then(() => {
    if (currentTab === 'logs' && selected) loadLog();
    if (currentTab === 'network' && selected) loadTunnelStatus();
}).catch(() => {}), 3000);

// Smooth 1-second countdown / preview refresh (authoritative data refreshes every 3s above).
setInterval(() => {
    if (selected === null || document.hidden) return;
    const server = servers.find(entry => entry.id === selected);
    if (server) renderAutoShutdown(server);
}, 1000);

// When restoring from tray / hidden state, refresh immediately so schedule status is current.
document.addEventListener('visibilitychange', () => {
    if (!document.hidden && selected !== null) refresh().catch(() => {});
});

