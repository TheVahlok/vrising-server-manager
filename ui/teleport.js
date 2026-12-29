'use strict';

const teleportModes = {
    bring: 'Traer hacia mí',
    visit: 'Ir hacia el jugador',
    transfer: 'Enviar a otro jugador',
    map: 'Enviar a un punto del mapa',
};
const worldMapBounds = {west: -2700, east: -250, south: -2050, north: 350};
// Coordinates are X/Z in the game world. Regions are approximate visual guides.
const worldMapRegions = [
    ['Bosques de Oakveil', -2335, 65, 300, 265, '#6f3a4e'],
    ['Gloomrot norte', -1720, 125, 370, 240, '#5c3d46'],
    ['Gloomrot sur', -1580, -210, 350, 220, '#6b4a42'],
    ['Bosque maldito', -705, -35, 380, 285, '#4e3648'],
    ['Colinas de Silverlight', -2250, -705, 350, 400, '#774746'],
    ['Granjas de Dunley', -1385, -700, 505, 420, '#6f513f'],
    ['Ruinas de Mortium', -530, -530, 225, 295, '#7b3453'],
    ['Montañas sagradas', -710, -1010, 235, 230, '#574157'],
    ['Bosques de Farbane', -1435, -1510, 790, 435, '#4d3b40'],
];
const worldMapPoints = [
    ['Portal de Oakveil · oeste', -2465, -286], ['Portal de Oakveil · norte', -2175, 87],
    ['Portal de Gloomrot norte · oeste', -1901, -177], ['Portal de Gloomrot norte · norte', -1588, 147],
    ['Portal de Gloomrot sur', -1547, -282], ['Portal de Silverlight', -2087, -513],
    ['Portal de Dunley · noroeste', -1650, -632], ['Portal de Dunley · suroeste', -1619, -1035],
    ['Portal de Dunley · noreste', -1148, -670], ['Portal de Dunley · sureste', -1105, -1045],
    ['Portal del Bosque maldito · oeste', -985, -117], ['Portal del Bosque maldito · este', -544, -39],
    ['Portal de Mortium · norte', -696, -451], ['Portal de Mortium · sur', -663, -734],
    ['Portal de Mortium · este', -432, -504], ['Portal de las Montañas sagradas', -765, -999],
    ['Portal de Farbane · noroeste', -2101, -1208], ['Portal de Farbane · suroeste', -1812, -1829],
    ['Portal de Farbane · oeste', -1722, -1462], ['Portal de Farbane · centro', -1408, -1285],
    ['Portal de Farbane · noreste', -918, -1335], ['Portal de Farbane · sureste', -890, -1812],
];
let teleportTarget;
let teleportMode = 'bring';
let teleportPoint;
let teleportSending = false;

function canTeleport(player) {
    return !!player && player.online === true;
}

function resetTeleport() {
    teleportTarget = teleportPoint = null;
    teleportSending = false;
    byId('teleport-dialog').close();
}

function chooseTeleportMode(mode) {
    teleportMode = mode;
    copyStatus('teleport-status', '');
    renderTeleport();
}

function openTeleport(id = null) {
    const dialog = byId('teleport-dialog');
    if (!selected || dialog.open) return;
    teleportTarget = {server: selected, generation, id};
    teleportMode = id ? 'bring' : 'map';
    teleportPoint = null;
    byId('teleport-map-location').value = '';
    copyStatus('teleport-status', '');
    byId('teleport-modes').replaceChildren(...(id ? Object.entries(teleportModes) : []).map(([mode, label]) => {
        const button = playerElement('button', label);
        button.type = 'button';
        button.dataset.mode = mode;
        button.onclick = () => chooseTeleportMode(mode);
        return button;
    }));
    byId('teleport-modes').hidden = !id;
    dialog.showModal();
    renderTeleport();
}

function fillTeleportPlayers(control, rows, placeholder, preference = control.value) {
    const choices = rows.map(({id, player}) => [id, player.name || id]);
    const signature = JSON.stringify(choices);
    if (control.dataset.choices !== signature) {
        control.dataset.choices = signature;
        control.replaceChildren(new Option(placeholder, ''), ...choices.map(([id, name]) => new Option(name, id)));
    }
    control.value = choices.some(([id]) => id === preference) ? preference : '';
}

function teleportCharacterPreference(value) {
    const profileId = teleportTarget?.server;
    if (!profileId) return '';
    try {
        const key = 'teleport-character:' + profileId;
        if (value !== undefined) {
            if (value) localStorage.setItem(key, value);
            else localStorage.removeItem(key);
        }
        return localStorage.getItem(key) || '';
    } catch {
        return value ?? byId('teleport-character').value;
    }
}

function renderTeleport() {
    if (!teleportTarget || !byId('teleport-dialog').open) return;
    const {ready, needsConfirmation} = renderPlayerPlugin(teleportTarget, 'teleport', renderTeleport);
    const rows = playerSnapshot?.players || [];
    const targetId = teleportTarget.id;
    const row = rows.find(entry => entry.id === targetId);
    const player = row?.player;
    const eligible = rows.filter(entry => canTeleport(entry.player))
        .sort((a, b) => (a.player.name || a.id).localeCompare(b.player.name || b.id, 'es'));
    const possibleDestinations = eligible.filter(entry => entry.id !== targetId);
    const isMap = teleportMode === 'map';
    const isTransfer = teleportMode === 'transfer';
    const needsSelf = !targetId || teleportMode === 'bring' || teleportMode === 'visit';
    const character = byId('teleport-character');
    const destination = byId('teleport-destination');
    byId('teleport-title').textContent = targetId ? 'Teletransportar · ' + (player?.name || targetId) : 'Ir a un punto del mapa';
    byId('teleport-self-field').hidden = !needsSelf;
    byId('teleport-destination-field').hidden = !isTransfer;
    byId('teleport-map-field').hidden = !isMap;
    byId('teleport-fields').disabled = teleportSending;
    byId('teleport-close').disabled = teleportSending;
    for (const button of byId('teleport-modes').children) {
        button.setAttribute('aria-pressed', String(button.dataset.mode === teleportMode));
    }
    if (needsSelf) {
        fillTeleportPlayers(character, possibleDestinations, 'Elegí tu personaje', teleportCharacterPreference());
    }
    if (isTransfer) fillTeleportPlayers(destination, possibleDestinations, 'Elegí un jugador');
    if (isMap) drawTeleportMap();

    const submit = byId('teleport-send');
    submit.textContent = teleportSending ? 'Teletransportando…' : 'Teletransportar';
    submit.hidden = needsConfirmation;
    submit.disabled = !ready || teleportSending || (!!targetId && !canTeleport(player)) ||
        (needsSelf && !character.value) || (isTransfer && !destination.value) || (isMap && !teleportPoint);
}

function normalizeMapPoint(x, z) {
    const {west, east, north, south} = worldMapBounds;
    return [Math.round(Math.max(west, Math.min(east, x))), Math.round(Math.max(south, Math.min(north, z)))];
}

function selectMapPoint(x, z, label = '') {
    const [mapX, mapZ] = normalizeMapPoint(x, z);
    teleportPoint = {x: mapX, z: mapZ, label};
    if (!label) byId('teleport-map-location').value = '';
    copyStatus('teleport-status', '');
    renderTeleport();
}

function drawTeleportMap() {
    const canvas = byId('teleport-map');
    const ctx = canvas.getContext('2d');
    const {width, height} = canvas;
    const {west, east, north, south} = worldMapBounds;
    const sx = width / (east - west);
    const sz = height / (north - south);
    const plot = (x, z) => [(x - west) * sx, (north - z) * sz];
    const ocean = ctx.createLinearGradient(0, 0, width, height);
    ocean.addColorStop(0, '#1a0d16');
    ocean.addColorStop(1, '#0d070c');
    ctx.fillStyle = ocean;
    ctx.fillRect(0, 0, width, height);

    for (const [name, x, z, rx, rz, color] of worldMapRegions) {
        const [px, py] = plot(x, z);
        const gradient = ctx.createRadialGradient(px, py, 4, px, py, Math.max(rx * sx, rz * sz));
        gradient.addColorStop(0, color + '99');
        gradient.addColorStop(1, color + '18');
        ctx.beginPath();
        ctx.ellipse(px, py, rx * sx, rz * sz, 0, 0, 2 * Math.PI);
        ctx.fillStyle = gradient;
        ctx.fill();
        ctx.lineWidth = 1.2;
        ctx.strokeStyle = color + 'bb';
        ctx.stroke();
    }

    ctx.strokeStyle = '#f0c76e14';
    ctx.lineWidth = 1;
    ctx.beginPath();
    for (let x = -2500; x <= -500; x += 250) {
        const [left] = plot(x, north);
        ctx.moveTo(left, 0);
        ctx.lineTo(left, height);
    }
    for (let z = -2000; z <= 250; z += 250) {
        const [, top] = plot(west, z);
        ctx.moveTo(0, top);
        ctx.lineTo(width, top);
    }
    ctx.stroke();

    ctx.font = '600 13px "Instrument Sans", system-ui';
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    for (const [name, x, z] of worldMapRegions) {
        const [px, py] = plot(x, z);
        ctx.strokeStyle = 'rgba(15, 5, 11, .85)';
        ctx.lineWidth = 4;
        ctx.strokeText(name, px, py);
        ctx.fillStyle = '#f0d7df';
        ctx.fillText(name, px, py);
    }
    for (const [, x, z] of worldMapPoints) {
        const [px, py] = plot(x, z);
        ctx.fillStyle = '#efc76e';
        ctx.fillRect(px - 3, py - 3, 6, 6);
    }

    const selectedPoint = byId('teleport-point');
    if (!teleportPoint) {
        if (selectedPoint.textContent !== 'Elegí un punto en el mapa.') selectedPoint.textContent = 'Elegí un punto en el mapa.';
        return;
    }
    const [x, y] = plot(teleportPoint.x, teleportPoint.z);
    ctx.beginPath();
    ctx.arc(x, y, 12, 0, Math.PI * 2);
    ctx.fillStyle = 'rgba(223, 49, 87, .28)';
    ctx.fill();
    ctx.beginPath();
    ctx.arc(x, y, 7, 0, Math.PI * 2);
    ctx.fillStyle = '#df3157';
    ctx.fill();
    ctx.strokeStyle = '#fff1f5';
    ctx.lineWidth = 2.5;
    ctx.stroke();
    const detail = [teleportPoint.label, 'X ' + teleportPoint.x + ' · Z ' + teleportPoint.z].filter(Boolean).join(' · ');
    if (selectedPoint.textContent !== detail) selectedPoint.textContent = detail;
}

function initTeleport() {
    const dialog = byId('teleport-dialog');
    const canvas = byId('teleport-map');
    byId('teleport-self').onclick = () => openTeleport();
    byId('teleport-close').onclick = () => dialog.close();
    dialog.oncancel = event => { if (teleportSending) event.preventDefault(); };
    dialog.onclose = () => { if (!dialog.open) teleportTarget = teleportPoint = null; };
    byId('teleport-character').onchange = event => {
        teleportCharacterPreference(event.currentTarget.value);
        renderTeleport();
    };
    byId('teleport-destination').onchange = renderTeleport;

    const locations = byId('teleport-map-location');
    locations.replaceChildren(new Option('Elegí un portal', ''), ...worldMapPoints.map(([name], i) => new Option(name, i)));
    locations.onchange = () => {
        if (!locations.value) return;
        const [name, x, z] = worldMapPoints[Number(locations.value)];
        selectMapPoint(x, z, name);
    };
    canvas.onclick = event => {
        if (teleportSending) return;
        const rect = canvas.getBoundingClientRect();
        const {west, east, north, south} = worldMapBounds;
        const x = west + (event.clientX - rect.left) / rect.width * (east - west);
        const z = north - (event.clientY - rect.top) / rect.height * (north - south);
        const index = worldMapPoints.findIndex(([, px, pz]) =>
            Math.hypot((x - px) / (east - west) * rect.width, (z - pz) / (north - south) * rect.height) <= 7);
        locations.value = index >= 0 ? String(index) : '';
        if (index >= 0) locations.onchange();
        else selectMapPoint(x, z);
    };
    canvas.onkeydown = event => {
        const movement = {ArrowLeft: [-1, 0], ArrowRight: [1, 0], ArrowUp: [0, 1], ArrowDown: [0, -1]}[event.key];
        if (teleportSending || !movement) return;
        event.preventDefault();
        const point = teleportPoint || {x: -1475, z: -850};
        const step = event.shiftKey ? 100 : 20;
        selectMapPoint(point.x + movement[0] * step, point.z + movement[1] * step);
    };
    byId('teleport-form').onsubmit = async event => {
        event.preventDefault();
        const target = teleportTarget;
        if (!target || byId('teleport-send').disabled) return;
        const self = byId('teleport-character').value;
        let request;
        if (teleportMode === 'map') {
            request = {steamId: target.id || self, x: teleportPoint.x, z: teleportPoint.z};
        } else if (teleportMode === 'bring') {
            request = {steamId: target.id, targetSteamId: self};
        } else if (teleportMode === 'visit') {
            request = {steamId: self, targetSteamId: target.id};
        } else {
            request = {steamId: target.id, targetSteamId: byId('teleport-destination').value};
        }
        teleportSending = true;
        copyStatus('teleport-status', '');
        renderTeleport();
        try {
            const {message} = await api('servers/' + target.server + '/teleport', request);
            if (teleportTarget === target) copyStatus('teleport-status', message);
        } catch (error) {
            if (teleportTarget === target) copyStatus('teleport-status', error.message, true);
        } finally {
            if (teleportTarget === target) {
                teleportSending = false;
                renderTeleport();
            }
        }
    };
}
