'use strict';
// ---------- Apagado automático y verificación de RCON ----------

let asMode = 'clock';
let asFormLoadedFor = null;
let asBusy = false;
let asDialogId = null;
let asPendingPayload = null;
let rconFixDialogId = null;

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
        copyError('as-confirm-error', error);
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
        if (selected === id) noticeError(error);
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
        if (selected === id) noticeError(error);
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
        if (selected === id && instance === generation) noticeError(error);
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
        copyError('rcon-fix-error', error);
        await refresh().catch(() => {});
    } finally {
        asBusy = false;
        byId('rcon-fix-cancel').disabled = byId('rcon-fix-submit').disabled = false;
        byId('rcon-fix-progress').hidden = true;
        renderOverview();
    }
};
