'use strict';

const playerOperations = {
    ban: ['Banear', 'El SteamID64 quedará en la lista de baneos. Si la instancia está activa, reiniciala para garantizar el bloqueo.'],
    unban: ['Quitar baneo', 'El SteamID64 saldrá de la lista de baneos de esta instancia.'],
    grant: ['Dar admin', 'El jugador podrá activar permisos de administrador con adminauth desde la consola del juego.'],
    revoke: ['Quitar admin', 'El SteamID64 saldrá de la lista de administradores. Si el permiso ya está activo, reiniciá la instancia.'],
};
let playerSnapshot = null;
let playerRequest = null;
let playerChange = null;
let playerTarget = null;
const preparingPlayerPlugin = new Set();

function renderPlayerPlugin(target, prefix, retryRender) {
    const status = playerSnapshot?.delivery;
    const server = servers.find(entry => entry.id === target.server);
    const running = playerSnapshot?.state === 'running' || !!server?.running;
    const preparing = preparingPlayerPlugin.has(target.server) || server?.job === 'Activando complemento de jugadores';
    const needsSetup = status === 'setup' || status === 'upgrade';
    const canPrepare = needsSetup && !server?.job && !preparing && !target.preparationStarted;
    const needsConfirmation = canPrepare && running;
    const button = byId(prefix + '-restart-confirm');
    button.hidden = !needsConfirmation;
    button.onclick = () => prepare(true);
    byId(prefix + '-close').textContent = needsConfirmation ? 'Ahora no' : 'Cerrar';

    let explanation = {
        waiting: 'Esperando al complemento del servidor…',
        failed: 'El complemento no está respondiendo. Revisá el registro de BepInEx de esta instancia.',
        stopped: 'Iniciá el servidor para usar el complemento.',
        unavailable: 'Esta acción requiere una instancia iniciada desde el gestor.',
    }[status] || '';
    if (needsConfirmation) {
        explanation = 'Hay que reiniciar ' + (server?.name || byId('name').textContent) +
            ' para activar el complemento. Los jugadores conectados se van a desconectar.';
    } else if (preparing || canPrepare) {
        explanation = 'Preparando el complemento…';
    } else if (needsSetup && server?.messageKind === 'error') {
        explanation = server.message.slice('Error: '.length);
    }
    const setup = byId(prefix + '-setup-text');
    if (setup.textContent !== explanation) setup.textContent = explanation;
    setup.hidden = !explanation;
    if (canPrepare && !running) prepare(false);
    return {ready: status === 'ready' && !server?.job, needsConfirmation};

    async function prepare(restartConfirmed) {
        if (target.preparationStarted || preparingPlayerPlugin.has(target.server)) return;
        target.preparationStarted = true;
        preparingPlayerPlugin.add(target.server);
        retryRender();
        try {
            await api('servers/' + target.server + '/action', {operation: 'enable-items', restartConfirmed});
            await refresh();
            await loadPlayers();
        } catch (error) {
            if (target.generation === generation && byId(prefix + '-dialog').open) {
                copyError(prefix + '-status', error);
            }
        } finally {
            preparingPlayerPlugin.delete(target.server);
            retryRender();
        }
    }
}

function playerStatus(message, error = false) {
    const status = byId('players-status');
    status.textContent = message;
    status.hidden = !message;
    status.classList.toggle('error', error === true || error === 'error');
    status.classList.toggle('warning', error === 'warning');
}

function resetPlayers() {
    playerSnapshot = playerRequest = playerChange = playerTarget = null;
    byId('player-dialog').close();
    resetTeleport();
    resetItems();
    byId('players-search').value = byId('players-filter').value = '';
    byId('player-manual').reset();
    byId('players-list').replaceChildren();
    byId('players-count').textContent = byId('players-source').textContent = '';
    byId('players-empty').hidden = true;
    byId('player-manual-submit').disabled = true;
    playerStatus('');
}

async function loadPlayers() {
    if (!selected || byId('players').hidden || playerRequest || playerChange) return;
    const request = {id: selected};
    playerRequest = request;
    byId('players-refresh').disabled = true;
    if (!playerSnapshot) byId('players-count').textContent = 'Cargando jugadores…';
    try {
        const snapshot = await api('servers/' + request.id + '/players');
        if (playerRequest !== request) return;
        if (JSON.stringify(snapshot) !== JSON.stringify(playerSnapshot)) {
            playerSnapshot = snapshot;
            renderPlayers();
        }
    } catch (error) {
        if (playerRequest !== request) return;
        playerSnapshot = null;
        renderPlayers();
        byId('players-source').textContent = error.message;
    } finally {
        if (playerRequest === request) {
            playerRequest = null;
            byId('players-refresh').disabled = false;
        }
    }
}

function playerElement(tag, text, className) {
    const node = document.createElement(tag);
    node.textContent = text;
    if (className) node.className = className;
    return node;
}

function renderPlayers() {
    const list = byId('players-list');
    const focus = list.contains(document.activeElement) ? document.activeElement.dataset : null;
    const {players = [], state, coverage} = playerSnapshot || {};
    const search = searchKey(byId('players-search').value.trim());
    const filter = byId('players-filter').value;
    const matches = {
        '': () => true,
        online: player => player.online === true,
        offline: player => player.online === false,
        admin: player => player.admin,
        banned: player => player.banned,
    }[filter];
    const visible = players.filter(({id, player}) => matches(player) &&
        (id.includes(search) || searchKey(player.name || '').includes(search)));
    visible.sort((a, b) => Number(b.player.online === true) - Number(a.player.online === true) ||
        (a.player.name || a.id).localeCompare(b.player.name || b.id, 'es'));
    byId('player-manual-submit').disabled = !playerSnapshot || state === 'busy' || !!playerChange;
    byId('players-source').textContent = !playerSnapshot ? '' :
        state === 'busy' ? 'Esperá a que termine la operación del servidor.' :
        state === 'unknown' ? 'El estado de conexión está disponible para instancias iniciadas desde el gestor.' :
        coverage === 'unavailable' ? 'No se pudo leer el registro del servidor.' :
        coverage === 'recent' ? 'Estados basados en los eventos del tramo más reciente del registro.' :
        'Estados basados en el registro de la instancia y sus listas de acceso.';
    const connected = players.filter(({player}) => player.online === true).length;
    byId('players-count').textContent = playerSnapshot
        ? visible.length + ' de ' + players.length + ' jugadores detectados' +
            (state === 'running' ? ' · ' + connected + ' conectados detectados' : '')
        : '';
    const empty = byId('players-empty');
    empty.hidden = !playerSnapshot || visible.length > 0;
    empty.textContent = players.length ? 'No hay jugadores que coincidan con la búsqueda.' :
        'Todavía no hay jugadores en el registro ni en las listas. También podés gestionar por SteamID64.';
    list.replaceChildren(...visible.map(renderPlayer));
    if (focus) {
        const replacement = [...list.querySelectorAll('button')].find(button =>
            button.dataset.id === focus.id && button.dataset.operation === focus.operation);
        (replacement || byId('players-search')).focus();
    }
    if (byId('teleport-dialog').open) renderTeleport();
    renderItemAvailability();
}

function renderPlayer({id, player}) {
    const row = playerElement('li', '', 'player-row');
    const identity = playerElement('div', '', 'player-identity');
    identity.append(playerElement('strong', player.name || 'Jugador sin nombre registrado'),
        playerElement('small', id));
    const badges = playerElement('div', '', 'player-badges');
    const status = player.online === true ? 'Conectado' :
        player.online === false ? 'Desconectado' : 'Estado desconocido';
    badges.append(playerElement('span', status, 'status' + (player.online ? ' running' : '')));
    if (player.admin) badges.append(playerElement('span', player.defaultAdmin ? 'Admin de instalación' : 'Admin', 'status'));
    if (player.banned) badges.append(playerElement('span', player.defaultBan ? 'Baneo de instalación' : 'En lista de baneos', 'status player-banned'));
    const actions = playerElement('div', '', 'actions');
    const give = playerElement('button', 'Dar objetos');
    give.type = 'button';
    give.dataset.id = id;
    give.dataset.operation = 'give-item';
    give.setAttribute('aria-haspopup', 'dialog');
    give.setAttribute('aria-label', 'Dar objetos a ' + (player.name || id));
    give.onclick = () => openItems(id, player.name);
    actions.append(give);
    const teleportable = canTeleport(player);
    const teleport = playerElement('button', 'Teletransportar');
    teleport.type = 'button';
    teleport.disabled = !teleportable;
    teleport.dataset.id = id;
    teleport.dataset.operation = 'teleport';
    teleport.setAttribute('aria-haspopup', 'dialog');
    teleport.setAttribute('aria-label', 'Teletransportes de ' + (player.name || id));
    if (!teleportable) teleport.title = 'El jugador debe estar conectado.';
    teleport.onclick = () => openTeleport(id);
    actions.append(teleport);
    for (const operation of [
        player.defaultAdmin ? null : player.admin ? 'revoke' : 'grant',
        player.defaultBan ? null : player.banned ? 'unban' : 'ban',
    ].filter(Boolean)) {
        const button = playerElement('button', playerOperations[operation][0], operation === 'ban' ? 'player-danger' : '');
        button.type = 'button';
        button.disabled = playerSnapshot.state === 'busy' || !!playerChange;
        button.dataset.id = id;
        button.dataset.operation = operation;
        button.setAttribute('aria-label', playerOperations[operation][0] + ' a ' + (player.name || id));
        button.onclick = () => confirmPlayerAction(id, operation, player.name);
        actions.append(button);
    }
    row.append(identity, badges, actions);
    return row;
}

function confirmPlayerAction(steamId, operation, name) {
    playerTarget = {id: selected, generation, steamId, operation};
    const [label, detail] = playerOperations[operation];
    byId('player-dialog-title').textContent = label;
    byId('player-dialog-target').textContent = [name, steamId, byId('name').textContent].filter(Boolean).join(' · ');
    byId('player-dialog-description').textContent = detail;
    byId('player-confirm').textContent = label;
    byId('player-dialog').showModal();
}

function initPlayers() {
    initItems();
    byId('players-search').oninput = byId('players-filter').onchange = renderPlayers;
    byId('players-refresh').onclick = loadPlayers;
    byId('player-cancel').onclick = () => byId('player-dialog').close();
    byId('player-manual').onsubmit = event => {
        event.preventDefault();
        const {steamId, operation} = Object.fromEntries(new FormData(event.currentTarget));
        const name = playerSnapshot?.players.find(player => player.id === steamId)?.player.name;
        confirmPlayerAction(steamId, operation, name);
    };
    byId('player-confirm-form').onsubmit = async event => {
        event.preventDefault();
        const target = playerTarget;
        if (!target || target.generation !== generation || playerChange) return;
        playerChange = target;
        playerRequest = null;
        byId('player-dialog').close();
        renderPlayers();
        playerStatus('Guardando…');
        try {
            const {message} = await api('servers/' + target.id + '/players', {
                steamId: target.steamId,
                operation: target.operation,
            });
            if (target.generation === generation) playerStatus(message);
        } catch (error) {
            if (target.generation === generation) playerStatus(error.message, apiErrorKind(error));
        } finally {
            if (playerChange === target) {
                playerChange = null;
                byId('players-refresh').disabled = false;
                renderPlayers();
                loadPlayers();
            }
        }
    };
    setInterval(loadPlayers, 8000);
}
