'use strict';
const byId = id => document.getElementById(id);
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
let asMode = 'clock';
let asFormLoadedFor = null;
let asBusy = false;
let asDialogId = null;
let asPendingPayload = null;
let rconFixDialogId = null;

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

function serverMessageTone(server) {
    return ['success', 'warning', 'error'].includes(server?.messageKind) ? server.messageKind : 'info';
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

// ---------- Apagado automático y verificación de RCON ----------

const pad2 = value => String(value).padStart(2, '0');

function formatClockDate(ms) {
    const date = new Date(Number(ms));
    const now = new Date();
    const startToday = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
    const startTarget = new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
    const dayDiff = Math.round((startTarget - startToday) / 86400000);
    const time = pad2(date.getHours()) + ':' + pad2(date.getMinutes());
    if (dayDiff === 0) return 'hoy a las ' + time;
    if (dayDiff === 1) return 'mañana a las ' + time;
    return pad2(date.getDate()) + '/' + pad2(date.getMonth() + 1) + ' a las ' + time;
}

function formatRemainingWords(ms) {
    const totalSecs = Math.max(0, Math.ceil(Number(ms) / 1000));
    if (totalSecs < 60) return totalSecs <= 1 ? '1 segundo' : totalSecs + ' segundos';
    const totalMin = Math.floor(totalSecs / 60);
    const pMin = n => (n <= 1 ? '1 minuto' : n + ' minutos');
    const pHour = n => (n <= 1 ? '1 hora' : n + ' horas');
    if (totalMin < 60) return pMin(totalMin);
    const totalH = Math.floor(totalMin / 60);
    if (totalH < 24) {
        const remMin = totalMin % 60;
        return remMin === 0 ? pHour(totalH) : pHour(totalH) + ' y ' + pMin(remMin);
    }
    const days = Math.floor(totalH / 24);
    const remH = totalH % 24;
    const dayText = days === 1 ? '1 día' : days + ' días';
    return remH === 0 ? dayText : dayText + ' y ' + pHour(remH);
}

function setAutoShutdownMode(mode) {
    asMode = mode === 'countdown' ? 'countdown' : 'clock';
    for (const btn of document.querySelectorAll('[data-as-mode]')) {
        btn.setAttribute('aria-pressed', String(btn.dataset.asMode === asMode));
    }
    byId('as-clock-fields').hidden = asMode !== 'clock';
    byId('as-countdown-fields').hidden = asMode !== 'countdown';
    updateAsPreview();
}

function syncAsFormFromServer(server) {
    const entry = server?.autoShutdown;
    if (entry) {
        setAutoShutdownMode(entry.mode === 'countdown' ? 'countdown' : 'clock');
        if (entry.mode === 'clock') {
            byId('as-time').value = pad2(entry.hour) + ':' + pad2(entry.minute);
            byId('as-repeat').checked = entry.repeatDaily === true;
        } else {
            byId('as-hours').value = String(entry.hours ?? 0);
            byId('as-minutes').value = String(entry.minutes ?? 0);
        }
    } else {
        setAutoShutdownMode('clock');
        byId('as-time').value = '23:00';
        byId('as-repeat').checked = false;
        byId('as-hours').value = '1';
        byId('as-minutes').value = '0';
    }
}

function readAsFormPayload() {
    // Exclusivity is strict: only fields of the visible mode are read. The other mode
    // is hidden and never inspected here (and backend ignores it too).
    if (asMode === 'clock') {
        const raw = byId('as-time').value.trim();
        const match = /^(\d{2}):(\d{2})$/.exec(raw);
        if (!match) return {ok: false, error: 'Elegí una hora válida en formato HH:MM.'};
        const hour = Number(match[1]);
        const minute = Number(match[2]);
        if (hour > 23 || minute > 59) return {ok: false, error: 'La hora debe ser entre 00:00 y 23:59.'};
        const now = new Date();
        let target = new Date(now.getFullYear(), now.getMonth(), now.getDate(), hour, minute, 0, 0).getTime();
        // Same 30s minimum-lead rule as the backend.
        for (let i = 0; i < 3 && target - now.getTime() < 30000; i++) {
            target = new Date(now.getFullYear(), now.getMonth(), now.getDate() + i + 1, hour, minute, 0, 0).getTime();
        }
        return {
            ok: true,
            payload: {mode: 'clock', hour, minute, repeatDaily: byId('as-repeat').checked},
            deadlineMs: target,
        };
    }
    const hoursText = byId('as-hours').value.trim();
    const minutesText = byId('as-minutes').value.trim();
    if (!/^\d+$/.test(hoursText) || !/^\d+$/.test(minutesText)) {
        return {ok: false, error: 'Ingresá horas y minutos con números enteros (sin negativos).'};
    }
    const hours = Number(hoursText);
    const minutes = Number(minutesText);
    if (minutes > 59) return {ok: false, error: 'Los minutos deben estar entre 0 y 59.'};
    if (hours > 720 || hours * 60 + minutes > 43200) {
        return {ok: false, error: 'Como máximo se puede programar con 30 días de anticipación.'};
    }
    if (hours === 0 && minutes === 0) return {ok: false, error: 'Ingresá al menos 1 minuto para el apagado.'};
    return {
        ok: true,
        payload: {mode: 'countdown', hours, minutes},
        deadlineMs: Date.now() + (hours * 60 + minutes) * 60000,
    };
}

function updateAsPreview() {
    const preview = byId('as-preview');
    if (!preview || byId('as-form').hidden) return;
    const parsed = readAsFormPayload();
    if (!parsed.ok) {
        preview.textContent = parsed.error;
        preview.classList.add('invalid');
        return;
    }
    preview.classList.remove('invalid');
    const remaining = parsed.deadlineMs - Date.now();
    // Explicit conditional wording + draft-like styling so a preview never looks like an active schedule.
    let text = 'Vista previa: si confirmás, se apagaría ' + formatClockDate(parsed.deadlineMs) + ' (en ' + formatRemainingWords(remaining) + ').';
    if (parsed.payload.mode === 'clock' && parsed.payload.repeatDaily) {
        text += ' Se repetiría todos los días a las ' + pad2(parsed.payload.hour) + ':' + pad2(parsed.payload.minute) + ' si el servidor está activo a esa hora.';
    }
    if (remaining <= 300000) text += ' Por ser 5 minutos o menos, sólo se enviaría el aviso inicial.';
    preview.textContent = text;
}

function renderAutoShutdown(server) {
    const entry = server.autoShutdown || null;
    const rcon = server.rconHealth || {state: server.running ? 'checking' : 'not_running', detail: ''};
    const activeBox = byId('as-active');
    const tag = byId('as-tag');

    tag.hidden = false;
    tag.classList.toggle('crimson', !!entry);
    tag.textContent = entry ? (entry.repeatDaily ? 'Diario programado' : 'Programado') : 'Sin programar';

    byId('fact-autoshutdown').textContent = entry
        ? (entry.repeatDaily ? 'Diario · ' : '') + formatClockDate(entry.deadlineMs)
        : 'Desactivado';

    activeBox.hidden = !entry;
    if (entry) {
        const remaining = entry.deadlineMs - Date.now();
        byId('as-active-title').textContent = server.job && server.job.includes('Apagado')
            ? 'Apagando con guardado…'
            : (entry.repeatDaily ? 'Apagado automático diario activo' : 'Apagado automático programado');
        let when = 'Apagado previsto: ' + formatClockDate(entry.deadlineMs);
        if (remaining > 0) when += ' (en ' + formatRemainingWords(remaining) + ')';
        else when += ' (aplicando ahora…)';
        byId('as-active-when').textContent = when;

        const initialLabel = entry.initialSent
            ? 'Aviso inicial: enviado'
            : 'Aviso inicial: pendiente (se envía con el servidor activo)';
        let reminderLabel = 'Recordatorio 5 min antes: pendiente';
        if (entry.reminderSent && entry.reminderSkipped) reminderLabel = 'Recordatorio 5 min antes: no aplica (aviso con 5 min o menos)';
        else if (entry.reminderSent) reminderLabel = 'Recordatorio 5 min antes: enviado';
        byId('as-active-steps').textContent = initialLabel + ' · ' + reminderLabel;

        const note = entry.note || '';
        byId('as-active-note').textContent = note;
        byId('as-active-note').hidden = !note;

        byId('as-cancel').disabled = asBusy || !!server.job;
        byId('as-cancel').title = server.job ? 'Esperá a que termine la operación en curso.' : 'Cancela el apagado programado y avisa a los jugadores';
    }

    const rconPanel = byId('as-rcon-panel');
    const stoppedNote = byId('as-stopped-note');
    const form = byId('as-form');

    if (server.job) {
        form.hidden = true;
        rconPanel.hidden = true;
        stoppedNote.hidden = false;
        byId('as-stopped-text').textContent = 'Operación en curso (' + server.job + '). La programación del apagado automático se actualiza sola al terminar.';
        return;
    }

    if (!server.running) {
        form.hidden = true;
        rconPanel.hidden = true;
        stoppedNote.hidden = false;
        byId('as-stopped-text').textContent = (server.state === 'external' || server.state === 'unknown')
            ? 'Esta instancia está abierta fuera del gestor o su estado no está confirmado. Para avisar a los jugadores y apagar con guardado desde acá, iniciá el servidor desde el gestor.'
            : 'El servidor está detenido. Iniciá el servidor desde el gestor para comprobar que RCON funcione y programar el apagado automático.';
        return;
    }

    stoppedNote.hidden = true;
    const rconOk = rcon.state === 'ok';
    form.hidden = !rconOk;
    rconPanel.hidden = rconOk;

    if (rconOk) {
        if (asFormLoadedFor !== server.id) {
            syncAsFormFromServer(server);
            asFormLoadedFor = server.id;
        }
        byId('as-submit').textContent = entry ? 'Actualizar horario' : 'Programar apagado';
        byId('as-submit').disabled = asBusy;
        updateAsPreview();
        return;
    }

    // RCON not verified working: never offer the schedule form.
    // While the world is still loading, RCON often isn't listening yet: show ONE calm
    // waiting message with no correction buttons or manual troubleshooting guide that
    // would contradict "no hace falta hacer nada". Once loaded (or startup times out and
    // becomes 'unconfirmed'), the real RCON status and correction actions appear.
    if (server.state === 'loading') {
        byId('as-rcon-title').textContent = 'El servidor está cargando el mundo';
        byId('as-rcon-text').textContent = 'Todavía está iniciando y RCON puede tardar un poco más en abrir. No hace falta que hagas nada: lo seguimos comprobando en segundo plano cada pocos segundos. Cuando termine de arrancar vas a poder programar el apagado automático (o corregir RCON sólo si hiciera falta).';
        byId('as-rcon-fix').hidden = true;
        byId('as-rcon-fix').disabled = true;
        byId('as-rcon-check').disabled = true;
        byId('as-rcon-help').hidden = true;
        return;
    }

    let title = 'RCON todavía no está listo';
    let text = rcon.detail || 'Necesitamos verificar la comunicación con el servidor para enviar los avisos a los jugadores.';
    if (rcon.state === 'checking') {
        title = 'Comprobando que RCON funcione…';
        text = rcon.detail || 'Estamos comprobando en vivo la conexión y la contraseña de RCON. Si responde, el formulario aparece solo en un instante.';
    } else if (rcon.state === 'disabled') {
        title = 'RCON está apagado en este servidor';
        text = 'El servidor está activo, pero el canal interno para mandar mensajes a los jugadores (RCON) está desactivado. Sin RCON funcionando no podemos garantizar los avisos del apagado, así que no habilitamos la programación todavía.';
    } else if (rcon.state === 'config_invalid') {
        title = 'Falta configurar RCON';
        text = (rcon.detail || 'Falta el puerto o la contraseña.') + ' Podemos completar una configuración local válida por vos para que el servidor pueda recibir los avisos.';
    } else if (rcon.state === 'auth_failed') {
        title = 'RCON rechaza la contraseña guardada';
        text = 'El canal responde, pero no acepta la contraseña del archivo de configuración (por ejemplo si se cambió sin reiniciar el servidor). Podemos dejarlo igual en archivo y servidor con una corrección y reinicio con guardado.';
    } else if (rcon.state === 'unreachable') {
        title = 'RCON no responde en esta computadora';
        text = (rcon.detail || '') + ' Antes de ofrecerte la configuración queremos asegurarnos de que los mensajes a los jugadores van a llegar. Probá corregirlo automáticamente o revisá los pasos simples de abajo.';
    }

    byId('as-rcon-title').textContent = title;
    byId('as-rcon-text').textContent = text;
    const canFix = ['disabled', 'config_invalid', 'auth_failed', 'unreachable'].includes(rcon.state);
    byId('as-rcon-fix').hidden = !canFix;
    byId('as-rcon-fix').disabled = asBusy;
    byId('as-rcon-check').disabled = asBusy || rcon.state === 'checking';
    byId('as-rcon-help').hidden = rcon.state === 'checking';
}

for (const btn of document.querySelectorAll('[data-as-mode]')) {
    btn.onclick = () => setAutoShutdownMode(btn.dataset.asMode);
}
for (const id of ['as-time', 'as-repeat', 'as-hours', 'as-minutes']) {
    byId(id).addEventListener('input', updateAsPreview);
    byId(id).addEventListener('change', updateAsPreview);
}

byId('as-form').onsubmit = event => {
    event.preventDefault();
    const server = servers.find(item => item.id === selected);
    if (!server || asBusy) return;
    if (!server.running || server.job || server.rconHealth?.state !== 'ok') {
        notice('Todavía no está verificado RCON en esta instancia. Revisá el estado de RCON antes de programar.', 'warning');
        return;
    }
    const parsed = readAsFormPayload();
    if (!parsed.ok) {
        notice(parsed.error, 'error');
        byId(asMode === 'clock' ? 'as-time' : 'as-hours').focus();
        return;
    }
    const replacing = !!server.autoShutdown;
    asDialogId = server.id;
    asPendingPayload = parsed.payload;
    byId('as-dialog-title').textContent = replacing ? 'Actualizar apagado automático' : 'Programar apagado automático';
    byId('as-confirm-target').textContent = server.name + ' · ' + formatClockDate(parsed.deadlineMs)
        + ' (en ' + formatRemainingWords(parsed.deadlineMs - Date.now()) + ')';
    const withinFive = parsed.deadlineMs - Date.now() <= 300000;
    let impact = 'Se enviará ahora un mensaje a todos los jugadores indicando el tiempo de apagado.';
    impact += withinFive
        ? ' Como faltan 5 minutos o menos, ese único aviso ya indica los minutos exactos y no se manda un segundo recordatorio.'
        : ' Además se enviará un recordatorio a los jugadores 5 minutos antes del apagado.';
    impact += ' A la hora indicada los jugadores se desconectarán y el servidor guardará la partida para apagarse de forma controlada (no se reinicia solo).';
    if (parsed.payload.repeatDaily) {
        impact += ' Además queda repetición diaria activada: todos los días a las ' + pad2(parsed.payload.hour) + ':' + pad2(parsed.payload.minute)
            + ' volverá a avisar y apagar si el servidor está encendido.';
    }
    if (replacing) impact += ' Si confirmás, reemplaza al horario que tenías programado (si falla el envío del aviso, el horario anterior sigue vigente).';
    byId('as-confirm-impact').textContent = impact;
    byId('as-confirm-progress').hidden = true;
    copyStatus('as-confirm-status', '');
    copyStatus('as-confirm-error', '');
    byId('as-confirm-cancel').disabled = byId('as-confirm-submit').disabled = false;
    byId('as-dialog').showModal();
};

byId('as-confirm-cancel').onclick = () => {
    if (!asBusy) {
        asDialogId = null;
        asPendingPayload = null;
        byId('as-dialog').close();
    }
};
byId('as-dialog').addEventListener('cancel', event => { if (asBusy) event.preventDefault(); });
byId('as-dialog').addEventListener('close', () => {
    if (!asBusy) { asDialogId = null; asPendingPayload = null; }
});

byId('as-confirm-form').onsubmit = async event => {
    event.preventDefault();
    if (asBusy || asDialogId === null || !asPendingPayload) return;
    const id = asDialogId;
    const payload = asPendingPayload;
    const instance = generation;
    asBusy = true;
    byId('as-confirm-cancel').disabled = byId('as-confirm-submit').disabled = true;
    byId('as-confirm-progress').hidden = false;
    copyStatus('as-confirm-error', '');
    copyStatus('as-confirm-status', 'Enviando aviso inicial a los jugadores por RCON y guardando el horario…');
    try {
        const result = await api('servers/' + id + '/auto-shutdown', payload);
        byId('as-dialog').close();
        asDialogId = null;
        asPendingPayload = null;
        await refresh().catch(() => {});
        if (selected === id && instance === generation) {
            asFormLoadedFor = id;
            notice(result.message || 'Apagado automático programado.', result.warning ? 'warning' : 'success');
            renderOverview();
        }
    } catch (error) {
        copyStatus('as-confirm-status', '');
        copyStatus('as-confirm-error', error.message, true);
        await refresh().catch(() => {});
    } finally {
        asBusy = false;
        byId('as-confirm-cancel').disabled = byId('as-confirm-submit').disabled = false;
        byId('as-confirm-progress').hidden = true;
        if (!byId('as-dialog').open) copyStatus('as-confirm-status', '');
        renderOverview();
    }
};

byId('as-cancel').onclick = async () => {
    const id = selected;
    if (!id || asBusy) return;
    asBusy = true;
    renderOverview();
    try {
        const result = await api('servers/' + id + '/auto-shutdown-cancel', {});
        await refresh().catch(() => {});
        if (selected === id) notice(result.message || 'Apagado automático cancelado.', result.warning ? 'warning' : 'success');
    } catch (error) {
        if (selected === id) notice(error.message, 'error');
    } finally {
        asBusy = false;
        renderOverview();
    }
};

byId('as-rcon-check').onclick = async () => {
    const id = selected;
    if (!id || asBusy) return;
    asBusy = true;
    renderOverview();
    try {
        await api('servers/' + id + '/rcon-check', {});
        await refresh().catch(() => {});
    } catch (error) {
        if (selected === id) notice(error.message, 'error');
    } finally {
        asBusy = false;
        renderOverview();
    }
};

byId('as-rcon-fix').onclick = async () => {
    const id = selected;
    if (!id || asBusy) return;
    const instance = generation;
    asBusy = true;
    renderOverview();
    try {
        // Step 1: live check (never restart if RCON already recovered) + safe JSON correction.
        const result = await api('servers/' + id + '/rcon-fix', {confirmed: false});
        await refresh().catch(() => {});
        if (selected !== id || instance !== generation) return;
        if (result.alreadyOk) {
            notice(result.message || 'RCON ya responde correctamente.', 'success');
        } else if (result.requiresConfirmation) {
            rconFixDialogId = id;
            byId('rcon-fix-target').textContent = 'Servidor: ' + (servers.find(item => item.id === id)?.name || id);
            let text = 'Ya corregimos los ajustes de RCON en el archivo de configuración (guardamos una copia de seguridad). '
                + 'Para aplicarlo ahora hay que reiniciar el servidor: se guardará la partida al apagarse y volverá a iniciar solo en unos segundos. '
                + 'Los jugadores conectados se van a desconectar durante el reinicio.';
            if (result.hadSchedule) text += ' Además, el apagado automático que tenías programado se cancelará con este reinicio.';
            byId('rcon-fix-impact').textContent = text;
            byId('rcon-fix-progress').hidden = true;
            copyStatus('rcon-fix-status', '');
            copyStatus('rcon-fix-error', '');
            byId('rcon-fix-cancel').disabled = byId('rcon-fix-submit').disabled = false;
            byId('rcon-fix-dialog').showModal();
        } else {
            notice(result.message || 'Configuración de RCON corregida.', result.needsExternalRestart ? 'warning' : 'info');
        }
    } catch (error) {
        if (selected === id && instance === generation) notice(error.message, 'error');
    } finally {
        asBusy = false;
        renderOverview();
    }
};

byId('rcon-fix-cancel').onclick = () => {
    if (!asBusy) {
        rconFixDialogId = null;
        byId('rcon-fix-dialog').close();
        notice('No se reinició el servidor. El RCON quedó corregido en el archivo y se aplicará en el próximo reinicio.', 'info');
    }
};
byId('rcon-fix-dialog').addEventListener('cancel', event => { if (asBusy) event.preventDefault(); });
byId('rcon-fix-dialog').addEventListener('close', () => {
    if (!asBusy) rconFixDialogId = null;
});

byId('rcon-fix-form').onsubmit = async event => {
    event.preventDefault();
    if (asBusy || rconFixDialogId === null) return;
    const id = rconFixDialogId;
    asBusy = true;
    byId('rcon-fix-cancel').disabled = byId('rcon-fix-submit').disabled = true;
    byId('rcon-fix-progress').hidden = false;
    copyStatus('rcon-fix-error', '');
    copyStatus('rcon-fix-status', 'Iniciando reinicio controlado con guardado…');
    try {
        const result = await api('servers/' + id + '/rcon-fix', {confirmed: true});
        byId('rcon-fix-dialog').close();
        rconFixDialogId = null;
        await refresh().catch(() => {});
        notice(result.message || 'Reinicio en curso para aplicar RCON.', 'info');
    } catch (error) {
        copyStatus('rcon-fix-status', '');
        copyStatus('rcon-fix-error', error.message, true);
        await refresh().catch(() => {});
    } finally {
        asBusy = false;
        byId('rcon-fix-cancel').disabled = byId('rcon-fix-submit').disabled = false;
        byId('rcon-fix-progress').hidden = true;
        renderOverview();
    }
};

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
        if (request === generation) notice(error.message, 'error');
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

let tunnelFormLoadedFor = null;
let tunnelStatusRequest = 0;
let tunnelPanelToken = 0;
let networkCheckToken = 0;

function setTunnelFormDisabled(disabled) {
    for (const id of ['tunnel-enabled', 'tunnel-exe', 'tunnel-browse', 'tunnel-args', 'tunnel-endpoint', 'tunnel-save']) {
        byId(id).disabled = disabled;
    }
}

function resetNetworkPanel() {
    tunnelFormLoadedFor = null;
    tunnelPanelToken++;
    tunnelStatusRequest++;
    networkCheckToken++;
    byId('tunnel-enabled').checked = false;
    byId('tunnel-exe').value = '';
    byId('tunnel-args').value = '';
    byId('tunnel-endpoint').value = '';
    byId('wan-ip').value = '';
    setTunnelFormDisabled(true);
    netText('tunnel-state', 'Cargando estado del túnel…');
    netText('tunnel-live-endpoint', '');
    netText('tunnel-endpoint-note', '');
    netText('tunnel-log', '');
    byId('network-results').hidden = true;
    copyStatus('network-status', '');
    byId('network-run').disabled = false;
}

async function loadTunnelPanel() {
    const id = selected;
    if (!id) return;
    if (tunnelFormLoadedFor !== id) {
        const instance = generation;
        const token = ++tunnelPanelToken;
        setTunnelFormDisabled(true);
        try {
            const status = await api('servers/' + id + '/tunnel');
            if (instance !== generation || token !== tunnelPanelToken || selected !== id || currentTab !== 'network') return;
            byId('tunnel-enabled').checked = status.config.enabled === true;
            byId('tunnel-exe').value = status.config.executable || '';
            byId('tunnel-args').value = (status.config.args || []).join('\n');
            byId('tunnel-endpoint').value = status.config.public_endpoint || '';
            tunnelFormLoadedFor = id;
            setTunnelFormDisabled(false);
        } catch (error) {
            if (instance === generation && token === tunnelPanelToken && selected === id) {
                netText('tunnel-state', 'No se pudo cargar la configuración del túnel. Volvé a abrir la pestaña para reintentar.');
                notice(error.message, 'error');
            }
            return;
        }
    }
    await loadTunnelStatus();
}

async function loadTunnelStatus() {
    const id = selected;
    if (!id || currentTab !== 'network') return;
    const instance = generation;
    const request = ++tunnelStatusRequest;
    try {
        const status = await api('servers/' + id + '/tunnel');
        if (instance !== generation || selected !== id || currentTab !== 'network' || request !== tunnelStatusRequest) return;
        byId('tunnel-state').textContent = status.running
            ? 'Cliente de túnel activo (proceso exclusivo de esta instancia).'
            : 'Cliente de túnel detenido.';
        byId('tunnel-live-endpoint').textContent = status.endpoint || 'No detectado';
        byId('tunnel-endpoint-note').textContent = status.endpointNote || '';
        const logNode = byId('tunnel-log');
        const logText = status.log || 'Todavía no hay registro del túnel.';
        if (logNode.textContent !== logText) {
            logNode.textContent = logText;
            logNode.scrollTop = logNode.scrollHeight;
        }
    } catch {
        // Keep previous live status on transient poll errors.
    }
}

byId('tunnel-browse').onclick = async () => {
    const instance = generation;
    try {
        const path = await api('pick-file');
        if (path && instance === generation) byId('tunnel-exe').value = path;
    } catch (error) { notice(error.message, 'error'); }
};

byId('tunnel-form').onsubmit = async event => {
    event.preventDefault();
    const id = selected;
    const instance = generation;
    if (!id || tunnelFormLoadedFor !== id) return;
    const payload = {
        enabled: byId('tunnel-enabled').checked,
        executable: byId('tunnel-exe').value.trim(),
        args: byId('tunnel-args').value.split(/\r?\n/).map(line => line.trim()).filter(Boolean),
        publicEndpoint: byId('tunnel-endpoint').value.trim(),
    };
    const button = byId('tunnel-save');
    button.disabled = true;
    try {
        const result = await api('servers/' + id + '/tunnel', payload);
        if (selected === id && instance === generation) notice(result.message, result.persistent ? 'info' : 'success');
        if (selected === id && instance === generation) await loadTunnelStatus();
    } catch (error) {
        if (selected === id && instance === generation) notice(error.message, 'error');
    } finally {
        if (tunnelFormLoadedFor === id && instance === generation) button.disabled = false;
    }
};

function netText(id, value) {
    byId(id).textContent = value || '';
}

function renderNetworkCheck(result) {
    const obs = result.stun.observation;
    netText('net-stun-text', result.stun.ok && obs
        ? 'IP pública observada: ' + obs.ip + ' · puerto mapeado del socket STUN: ' + obs.mapped_port + ' (puerto local efímero: ' + obs.local_ephemeral_port + ', servidor ' + obs.server + ').'
        : 'STUN no respondió dentro del tiempo acotado: ' + (result.stun.error || 'sin detalle.'));
    netText('net-stun-note', result.stun.note);
    netText('net-nat-text', result.nat.message);
    netText('net-wan-note', result.nat.wanNote);
    netText('net-local-game', result.local.game.message + ' (Puerto juego UDP ' + result.local.game.port + ')');
    netText('net-local-query', result.local.query.message + ' (Puerto consulta UDP ' + result.local.query.port + ')');
    netText('net-local-note', result.local.note);
    netText('net-endpoint-text', result.endpoint.value
        ? result.endpoint.value + ' · ' + result.endpoint.note
        : 'Sin endpoint: ' + result.endpoint.note);
    const ips = (result.endpoint.resolvedIps || []).join(', ');
    netText('net-endpoint-ips', result.endpoint.value
        ? (ips ? 'IPs resueltas para el host: ' + ips + '. ' : 'IPs del host: no resueltas. ') + (result.endpoint.dnsNote || '') + ' El host:puerto y las IPs se informan por separado.'
        : '');
    netText('net-ext-summary', result.internet.message);
    netText('net-ext-game', result.internet.game.message);
    netText('net-ext-query', result.internet.query.message);
    netText('net-a2s-cmd', result.internet.query.a2sCommand);
    netText('net-a2s-note', result.internet.query.reproducibleNote);
    byId('network-results').hidden = false;
}

byId('network-form').onsubmit = async event => {
    event.preventDefault();
    const id = selected;
    const instance = generation;
    if (!id) return;
    const token = ++networkCheckToken;
    const button = byId('network-run');
    button.disabled = true;
    copyStatus('network-status', 'Consultando STUN (sólo lectura)…');
    const current = () => token === networkCheckToken && instance === generation && selected === id;
    try {
        const result = await api('servers/' + id + '/network-check', {wanIp: byId('wan-ip').value});
        if (current()) {
            copyStatus('network-status', '');
            renderNetworkCheck(result);
        }
    } catch (error) {
        if (current()) copyStatus('network-status', error.message, true);
    } finally {
        if (current()) button.disabled = false;
    }
};

byId('net-a2s-copy').onclick = async () => {
    try {
        await navigator.clipboard.writeText(byId('net-a2s-cmd').textContent);
        notice('Comando de diagnóstico copiado.', 'success');
    } catch {
        notice('No se pudo copiar. Seleccioná y copiá el comando manualmente.', 'warning');
    }
};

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
    } catch (error) { notice(error.message, 'error'); }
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
    } catch (error) { notice(error.message, 'error'); }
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

let deleteTarget = null;
let deleteBusy = false;
const deleteDialog = byId('delete-dialog');
const deleteFilesInput = byId('delete-files');

function renderDeleteImpact() {
    const target = deleteTarget;
    if (!target) return;
    byId('delete-files-row').hidden = !target.managed;
    if (!target.managed) {
        byId('delete-impact').textContent =
            'Se quitará de la lista del gestor sin borrar ni modificar sus carpetas externas de instalación o datos. Después podés volver a importarlo.';
    } else if (deleteFilesInput.checked) {
        byId('delete-impact').textContent =
            'Se borrarán de forma permanente la instalación, la configuración y la partida guardada en la carpeta de la instancia. Esta pérdida no se puede deshacer.';
    } else {
        byId('delete-impact').textContent =
            'Por defecto sólo se quita del gestor y se conservan todos sus archivos en disco (instalación, configuración y partida). Después podés volver a importarlo.';
    }
    byId('delete-paths').textContent = target.managed && deleteFilesInput.checked
        ? 'Carpeta que se elimina: ' + target.root
        : 'Carpeta que se conserva: ' + target.root;
}

byId('delete-server').onclick = () => {
    const server = servers.find(entry => entry.id === selected);
    if (!server || deleteBusy || byId('delete-server').disabled) return;
    deleteTarget = {id: server.id, root: server.root, managed: server.managed};
    deleteFilesInput.checked = false;
    deleteFilesInput.disabled = false;
    byId('delete-confirm').disabled = byId('delete-cancel').disabled = false;
    byId('delete-progress').hidden = true;
    copyStatus('delete-status', '');
    copyStatus('delete-error', '');
    byId('delete-target').textContent = server.name + (server.managed ? '' : ' · Instalación importada');
    renderDeleteImpact();
    deleteDialog.showModal();
    byId('delete-cancel').focus();
};

deleteFilesInput.onchange = renderDeleteImpact;
byId('delete-cancel').onclick = () => {
    if (!deleteBusy) deleteDialog.close();
};
deleteDialog.addEventListener('cancel', event => {
    if (deleteBusy) event.preventDefault();
});
deleteDialog.addEventListener('close', () => {
    if (!deleteBusy) deleteTarget = null;
});

byId('delete-form').onsubmit = async event => {
    event.preventDefault();
    if (deleteBusy || !deleteTarget) return;
    const target = deleteTarget;
    const deleteFiles = target.managed && deleteFilesInput.checked;
    deleteBusy = true;
    byId('delete-confirm').disabled = byId('delete-cancel').disabled = deleteFilesInput.disabled = true;
    renderOverview();
    copyStatus('delete-error', '');
    copyStatus(
        'delete-status',
        deleteFiles
            ? 'Moviendo los archivos a una carpeta temporal y eliminándolos. No cierres el gestor…'
            : 'Retirando el servidor del gestor…'
    );
    byId('delete-progress').hidden = false;
    try {
        const result = await api('servers/' + target.id + '/delete', {confirmed: true, deleteFiles});
        byId('delete-dialog').close();
        deleteTarget = null;
        // Remove locally and invalidate in-flight list/detail snapshots before any further fetch.
        servers = servers.filter(server => server.id !== target.id);
        hiddenJobSeqs.delete(target.id);
        refreshSequence++;
        detailsEpochs.set(target.id, (detailsEpochs.get(target.id) || 0) + 1);
        pendingDetailsRefresh.delete(target.id);
        if (createNoticeFor === target.id) createNoticeFor = null;
        if (selected === target.id) {
            generation++;
            initializedDetailsFor = null;
            generalSnapshot = '';
            if (servers.length) {
                await select(servers[0].id);
            } else {
                selected = null;
                resetPlayers();
                byId('tabs').hidden = true;
                notice('');
                renderOverview();
            }
        } else {
            renderOverview();
        }
        // The deletion is already definitive: never let a follow-up poll failure hide the result/warning.
        refresh().catch(() => {});
        notice(result.message || 'Operación completada.', result.warning ? 'warning' : 'success');
    } catch (error) {
        if (deleteTarget && deleteTarget.id === target.id) {
            copyStatus('delete-status', '');
            copyStatus('delete-error', error.message, true);
        } else {
            notice(error.message, 'error');
        }
    } finally {
        deleteBusy = false;
        byId('delete-confirm').disabled = byId('delete-cancel').disabled = false;
        if (deleteTarget) deleteFilesInput.disabled = false;
        byId('delete-progress').hidden = true;
        renderOverview();
    }
};
byId('create-base-folder').oninput = () => {
    const value = byId('create-base-folder').value.trim();
    byId('create-base-hint').textContent = value
        ? 'Destino de la nueva instancia: ' + value.replace(/[\\/]+$/, '') + '\\server-{id} (el ID se asigna al crearla). No debe existir esa subcarpeta previamente.'
        : 'Se crea una subcarpeta propia server-{id} dentro de la carpeta elegida (con el ID que asigna el gestor). Si la dejás vacía se usa la carpeta predeterminada del gestor.';
};

let moveTarget = null;
let moveBusy = false;
const moveDialog = byId('move-dialog');

function isInsideFolder(child, parent) {
    const norm = value => value.replace(/\//g, '\\').replace(/\\+$/, '').toLowerCase();
    const c = norm(child);
    const p = norm(parent);
    return c === p || c.startsWith(p + '\\');
}

function updateMovePreview() {
    if (!moveTarget) return;
    const base = byId('move-base').value.trim().replace(/[\\/]+$/, '');
    const finalRoot = base ? base + '\\server-' + moveTarget.id : '';
    byId('move-preview').textContent = finalRoot
        ? 'Destino final previsto (debe ser nuevo): ' + finalRoot
        : 'Elegí o ingresá la carpeta base de destino para ver la subcarpeta exacta.';
    byId('move-confirm').disabled = moveBusy || !byId('move-confirm-check').checked || !base;
}

byId('move-server').onclick = () => {
    const server = servers.find(entry => entry.id === selected);
    if (!server || moveBusy || byId('move-server').disabled) return;
    const internalData = server.managed || isInsideFolder(server.data, server.root);
    moveTarget = {id: server.id, root: server.root, data: server.data, managed: server.managed, internalData};
    byId('move-base').value = '';
    byId('move-confirm-check').checked = false;
    byId('move-confirm-check').disabled = false;
    byId('move-base').disabled = false;
    byId('move-browse').disabled = false;
    byId('move-cancel').disabled = false;
    byId('move-progress').hidden = false;
    byId('move-progress').hidden = true;
    copyStatus('move-status', '');
    copyStatus('move-error', '');
    byId('move-origin').textContent = server.root + (server.managed ? '' : ' (instalación importada)');
    byId('move-origin-data').textContent = 'Carpeta de datos: ' + server.data + (internalData ? ' (interna a la instalación)' : ' (externa — no se traslada)');
    byId('move-impact').textContent = (!server.managed && !internalData)
        ? 'Se traslada la carpeta de instalación a la subcarpeta nueva indicada. La carpeta de datos externa queda intacta en su ubicación actual y sigue asociada. La instancia mantiene su carácter importado, su ID, configuración, respaldos y ajustes del túnel.'
        : (!server.managed
            ? 'Se traslada la carpeta de instalación junto con su carpeta de datos interna a la subcarpeta nueva y se actualizan sus rutas. La instancia mantiene su carácter importado, ID, configuración, respaldos y ajustes del túnel.'
            : 'Se traslada la carpeta completa de la instancia (instalación, save-data con la partida, permisos de jugadores, logs y complementos) a la subcarpeta nueva. Se conservan ID, configuración, partida, respaldos y estado del túnel (si el ejecutable del túnel está dentro de la instalación, su ruta se ajusta junto con el registro).')
        + ' Destino exclusivamente nuevo: nunca se fusiona ni sobrescribe carpetas existentes. Entre unidades se copia y verifica contenido antes de registrar y limpiar el origen; sólo se borra el origen si coincide con lo verificado.';
    updateMovePreview();
    moveDialog.showModal();
    byId('move-cancel').focus();
};

byId('move-base').oninput = updateMovePreview;
byId('move-confirm-check').onchange = updateMovePreview;
byId('move-browse').onclick = async () => {
    const instance = generation;
    try {
        const path = await api('pick-folder');
        if (path && moveTarget && !moveBusy && instance === generation) {
            byId('move-base').value = path;
            updateMovePreview();
        }
    } catch (error) {
        if (moveTarget) copyStatus('move-error', error.message, true);
    }
};
byId('move-cancel').onclick = () => {
    if (!moveBusy) moveDialog.close();
};
moveDialog.addEventListener('cancel', event => {
    if (moveBusy) event.preventDefault();
});
moveDialog.addEventListener('close', () => {
    if (!moveBusy) moveTarget = null;
});

byId('move-form').onsubmit = async event => {
    event.preventDefault();
    if (moveBusy || !moveTarget || !byId('move-confirm-check').checked) return;
    const target = moveTarget;
    const instance = generation;
    const baseFolder = byId('move-base').value.trim();
    if (!baseFolder) return;
    moveBusy = true;
    byId('move-confirm').disabled = byId('move-cancel').disabled = true;
    byId('move-base').disabled = byId('move-confirm-check').disabled = byId('move-browse').disabled = true;
    byId('move-progress').hidden = false;
    copyStatus('move-error', '');
    copyStatus('move-status', 'Moviendo instalación… Puede tardar si cambia de unidad. No cierres el gestor mientras tanto.');
    renderOverview();
    try {
        const result = await api('servers/' + target.id + '/move', {confirmed: true, baseFolder});
        byId('move-dialog').close();
        moveTarget = null;
        detailsEpochs.set(target.id, (detailsEpochs.get(target.id) || 0) + 1);
        pendingDetailsRefresh.delete(target.id);
        await refresh().catch(() => {});
        if (selected === target.id && instance === generation) {
            scheduleDetailsRefresh(target.id);
            if (result.tunnelExeChanged) {
                if (tunnelFormLoadedFor === target.id && typeof result.tunnelClientExe === 'string') {
                    byId('tunnel-exe').value = result.tunnelClientExe;
                } else {
                    tunnelFormLoadedFor = null;
                }
                if (currentTab === 'network') loadTunnelStatus();
            }
        }
        notice(result.message || 'Instalación movida.', result.warning ? 'warning' : 'success');
    } catch (error) {
        if (moveTarget && moveTarget.id === target.id) {
            copyStatus('move-status', '');
            copyStatus('move-error', error.message, true);
        } else {
            notice(error.message, 'error');
        }
        await refresh().catch(() => {});
    } finally {
        moveBusy = false;
        byId('move-progress').hidden = true;
        byId('move-cancel').disabled = byId('move-base').disabled = false;
        byId('move-confirm-check').disabled = byId('move-browse').disabled = false;
        updateMovePreview();
        renderOverview();
    }
};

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
        if (instance === generation) notice(error.message, 'error');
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
        } catch (error) { notice(error.message, 'error'); await refresh().catch(() => {}); }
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
}).catch(error => notice(error.message, 'error'));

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

const updateDialog = byId('update-dialog');
const updateStatus = byId('update-status');
const checkUpdate = byId('updates-check');
const installUpdate = byId('updates-install');
const closeUpdate = byId('updates-close');
const updateProgress = byId('updates-progress');

let licensesLoaded = false;
const licensesDetails = updateDialog.querySelector('details');
licensesDetails.addEventListener('toggle', async () => {
    if (!licensesDetails.open || licensesLoaded) return;
    const pre = byId('licenses-text');
    try {
        const response = await fetch('/licenses.txt');
        if (!response.ok) throw new Error('No se pudieron leer.');
        pre.textContent = await response.text();
        licensesLoaded = true;
    } catch {
        pre.textContent = 'No se pudieron cargar los textos desde el ejecutable; también están en la carpeta Licencias del paquete.';
    }
});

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
        updateAvailable = !!update;
        byId('update-badge').hidden = !updateAvailable;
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
