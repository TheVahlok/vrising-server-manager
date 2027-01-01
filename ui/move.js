'use strict';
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
        if (moveTarget) copyError('move-error', error);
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
            copyError('move-error', error);
        } else {
            noticeError(error);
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
