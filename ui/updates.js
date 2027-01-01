'use strict';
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
