'use strict';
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
            copyError('delete-error', error);
        } else {
            noticeError(error);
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
