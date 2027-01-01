'use strict';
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
                noticeError(error);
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
    } catch (error) { noticeError(error); }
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
        if (selected === id && instance === generation) noticeError(error);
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
        if (current()) copyError('network-status', error);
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
