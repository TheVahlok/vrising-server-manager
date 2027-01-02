'use strict';

const worldForm = document.getElementById('world');
const worldSearch = document.getElementById('world-search');
const worldCategory = document.getElementById('world-category');
const worldTools = document.getElementById('world-tools');
const worldGroups = document.getElementById('world-groups');
const worldEmpty = document.getElementById('world-empty');
const worldPreset = document.getElementById('world-preset');
const worldSave = document.getElementById('world-save');
const worldReset = document.getElementById('world-reset');
const worldStatus = document.getElementById('world-status');
const worldCount = document.getElementById('world-count');
const ruleDrafts = new Map();
let worldCatalogue;
let worldView = null;

function searchKey(text) {
    return text.normalize('NFD').replace(/[\u0300-\u036f]/g, '').toLowerCase();
}

function worldMessage(text) {
    worldStatus.textContent = text;
    worldStatus.hidden = !text;
}

function getRule(game, key) {
    return key.split('.').reduce((value, part) => value?.[part], game);
}

function loadWorldSettings(id, details, preserve = false) {
    const previous = worldView && worldView.id === id ? worldView : null;
    worldView = { id, game: details.game, preset: details.host.GameSettingsPreset || '',
        difficulty: details.difficulty || '', installed: details.worldInstalled, error: details.worldError,
        preparing: details.preparing, setupPending: details.setupPending, groups: [],
        saving: previous?.saving || false };
    renderWorldSettings(worldView, preserve);
}

async function renderWorldSettings(view, preserve = false) {
    const active = document.activeElement;
    const focusId = preserve && active && worldGroups.contains(active) ? active.id : '';
    const selection = focusId && typeof active.selectionStart === 'number'
        ? [active.selectionStart, active.selectionEnd] : null;
    if (!preserve) worldMessage('');
    worldGroups.replaceChildren();
    worldTools.hidden = true;
    worldPreset.hidden = true;
    worldEmpty.hidden = false;
    worldEmpty.textContent = view.error || 'Cargando ajustes…';
    if (view.error) return;
    try {
        worldCatalogue ??= fetch('/world-settings.json').then(response => {
            if (!response.ok) throw new Error('No se pudo cargar el catálogo de ajustes.');
            return response.json();
        }).catch(error => { worldCatalogue = null; throw error; });
        const catalogue = await worldCatalogue;
        if (view !== worldView) return;
        const draft = ruleDrafts.get(view.id) || new Map();
        ruleDrafts.set(view.id, draft);
        view.draft = draft;
        view.customize = Boolean(view.preset || view.difficulty);
        worldPreset.hidden = !view.customize;
        worldPreset.textContent = view.customize
            ? 'Preajuste activo: ' + [view.preset, view.difficulty].filter(Boolean).join(' · ')
                + '. Al guardar, se usarán estas reglas como base de una configuración personalizada.'
            : '';
        worldSave.textContent = view.customize ? 'Guardar como personalizado' : 'Guardar reglas';

        for (const group of catalogue) {
            const rules = group.rules.filter(rule => getRule(view.game, rule.key) != null);
            if (!rules.length) continue;
            const section = document.createElement('section');
            section.className = 'world-rule-group';
            const heading = document.createElement('h3');
            heading.textContent = group.title;
            section.append(heading);
            const rows = rules.map(rule => renderRule(view, group.title, rule, section));
            worldGroups.append(section);
            view.groups.push({title:group.title, section, rows});
        }

        if (view.preparing || !view.groups.length || (view.customize && !view.installed)) {
            worldGroups.replaceChildren();
            worldEmpty.hidden = false;
            worldEmpty.textContent = view.preparing
                ? 'Las reglas del mundo se habilitarán acá automáticamente al terminar la preparación del servidor.'
                : (view.setupPending
                    ? 'La preparación inicial todavía no terminó. Usá Reintentar instalación con SteamCMD para habilitar las reglas.'
                    : 'Instalá el servidor para cargar los ajustes de su versión.');
            return;
        }

        const category = worldCategory.value;
        worldCategory.replaceChildren(new Option('Todas las categorías', ''),
            ...view.groups.map(group => new Option(group.title, group.title)));
        worldCategory.value = view.groups.some(group => group.title === category) ? category : '';
        worldTools.hidden = false;
        filterWorldSettings(view);
        worldGroups.inert = Boolean(view.saving);
        if (focusId) {
            const next = document.getElementById(focusId);
            if (next) {
                next.focus({preventScroll: true});
                if (selection && typeof next.setSelectionRange === 'function') {
                    try { next.setSelectionRange(selection[0], selection[1]); } catch {}
                }
            }
        }
    } catch (error) {
        if (view === worldView) worldEmpty.textContent = error.message;
    }
}

function renderRule(view, group, rule, section) {
    const initial = getRule(view.game, rule.key);
    const row = document.createElement('div');
    row.className = 'world-rule';
    row.dataset.key = rule.key;
    const copy = document.createElement('div');
    const title = document.createElement('label');
    title.htmlFor = 'rule-' + rule.key;
    title.textContent = rule.title;
    const description = document.createElement('p');
    description.id = title.htmlFor + '-description';
    description.textContent = rule.description;
    copy.append(title, description);
    const control = document.createElement('div');
    control.className = 'world-rule-control';
    row.append(copy, control);
    section.append(row);
    let input, restore;
    const saveValue = (value, raw = value, valid = true) => {
        const existing = view.draft.get(rule.key);
        const before = existing?.before ?? initial;
        if (valid && value === before) view.draft.delete(rule.key);
        else view.draft.set(rule.key, {before, value, raw, valid});
        row.classList.toggle('world-rule-dirty', view.draft.has(rule.key));
        input.setAttribute('aria-invalid', String(!valid));
        updateWorldToolbar(view);
    };

    if (rule.kind === 'boolean') {
        const toggle = document.createElement('label');
        toggle.className = 'world-toggle';
        input = document.createElement('input');
        input.type = 'checkbox';
        input.setAttribute('role', 'switch');
        const track = document.createElement('span');
        track.className = 'world-toggle-track';
        track.setAttribute('aria-hidden','true');
        const state = document.createElement('span');
        state.setAttribute('aria-hidden','true');
        toggle.append(input, track, state);
        control.append(toggle);
        restore = value => {
            input.checked = value === true;
            state.textContent = input.checked ? 'Sí' : 'No';
        };
        input.onchange = () => { restore(input.checked); saveValue(input.checked); };
    } else if (rule.kind === 'choice') {
        input = document.createElement('select');
        const choices = rule.choices.map(choice => ({...choice}));
        const normalized = rule.indexed && typeof initial === 'number' ? choices[initial]?.value : initial;
        if (!choices.some(choice => choice.value === normalized)) {
            choices.unshift({value:initial, label:'Valor actual (' + initial + ')'});
        }
        input.replaceChildren(...choices.map(({value, label}) => new Option(label, JSON.stringify(value))));
        control.append(input);
        restore = value => { input.value = JSON.stringify(value === initial ? (normalized ?? initial) : value); };
        input.onchange = () => {
            const chosen = JSON.parse(input.value);
            saveValue(chosen === normalized ? initial : chosen);
        };
    } else {
        input = document.createElement('input');
        input.type = 'text';
        input.inputMode = rule.kind === 'integer' ? 'numeric' : 'decimal';
        input.spellcheck = false;
        input.autocomplete = 'off';
        const stepper = document.createElement('div');
        stepper.className = 'world-stepper';
        const minus = document.createElement('button');
        const plus = document.createElement('button');
        for (const [button, label, symbol] of [[minus,'Reducir','−'],[plus,'Aumentar','+']]) {
            button.type = 'button';
            button.textContent = symbol;
            button.setAttribute('aria-label',label + ' ' + rule.title);
        }
        const field = document.createElement('div');
        field.className = 'world-number';
        field.append(input);
        if (rule.unit) {
            const unit = document.createElement('span');
            unit.textContent = rule.unit;
            unit.setAttribute('aria-hidden','true');
            field.append(unit);
        }
        stepper.append(minus, field, plus);
        control.append(stepper);
        const feedback = document.createElement('small');
        feedback.id = title.htmlFor + '-validation';
        feedback.hidden = true;
        control.append(feedback);
        restore = value => { input.value = String(value); feedback.hidden = true; };
        const readNumber = () => {
            const text = input.value.trim().replace(',', '.');
            const value = /^-?(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?$/i.test(text) ? Number(text) : NaN;
            const valid = Number.isFinite(value) && (rule.kind !== 'integer' || Number.isSafeInteger(value))
                && (rule.min == null || value >= rule.min) && (rule.max == null || value <= rule.max);
            feedback.hidden = valid;
            feedback.textContent = rule.min != null && rule.max != null
                ? 'Ingresá un valor entre ' + rule.min + ' y ' + rule.max + '.'
                : 'Ingresá ' + (rule.kind === 'integer' ? 'un número entero' : 'un número válido') + '.';
            saveValue(valid ? value : null, input.value, valid);
        };
        input.addEventListener('input', readNumber);
        for (const [button, direction] of [[minus,-1],[plus,1]]) {
            button.onclick = () => {
                const raw = input.value.trim();
                const parsed = raw ? Number(raw.replace(',', '.')) : NaN;
                const current = Number.isFinite(parsed) ? parsed : initial;
                const next = Math.max(rule.min ?? -Infinity, Math.min(rule.max ?? Infinity,
                    Number((current + direction * rule.step).toPrecision(12))));
                restore(next);
                readNumber();
            };
        }
        input.setAttribute('aria-errormessage',feedback.id);
    }

    input.id = title.htmlFor;
    input.setAttribute('aria-describedby', description.id);
    const pending = view.draft.get(rule.key);
    restore(pending ? pending.raw : initial);
    row.classList.toggle('world-rule-dirty', !!pending);
    input.setAttribute('aria-invalid', String(pending?.valid === false));
    return {row, rule, initial, input, restore, match:searchKey([rule.key,rule.title,rule.description,group].join(' '))};
}

function updateWorldToolbar(view) {
    if (view !== worldView || !view.draft) return;
    const changed = view.draft.size;
    const invalid = Array.from(view.draft.values()).some(change => !change.valid);
    worldSave.disabled = !!view.saving || !changed || invalid;
    worldReset.disabled = !!view.saving || !changed;
    const visible = view.visible ?? 0;
    worldCount.textContent = visible + (visible === 1 ? ' ajuste' : ' ajustes') +
        (changed ? ' · ' + changed + (changed === 1 ? ' cambio pendiente' : ' cambios pendientes') : '');
}

function filterWorldSettings(view) {
    if (!view?.groups.length || worldTools.hidden) return;
    const words = searchKey(worldSearch.value).trim().split(/\s+/).filter(Boolean);
    let visible = 0;
    for (const group of view.groups) {
        let count = 0;
        for (const {row, match} of group.rows) {
            row.hidden = (worldCategory.value && group.title !== worldCategory.value) ||
                !words.every(word => match.includes(word));
            if (!row.hidden) count++;
        }
        group.section.hidden = count === 0;
        visible += count;
    }
    worldEmpty.hidden = visible !== 0;
    worldEmpty.textContent = 'No hay ajustes que coincidan con la búsqueda.';
    view.visible = visible;
    updateWorldToolbar(view);
}

worldSearch.oninput = worldCategory.onchange = () => filterWorldSettings(worldView);
worldReset.onclick = () => {
    const view = worldView;
    if (!view?.draft || view.saving) return;
    view.draft.clear();
    for (const group of view.groups) for (const {row, input, restore, initial} of group.rows) {
        row.classList.remove('world-rule-dirty');
        input.removeAttribute('aria-invalid');
        restore(initial);
    }
    worldMessage('');
    updateWorldToolbar(view);
};

worldForm.onsubmit = async event => {
    event.preventDefault();
    const view = worldView;
    if (!view?.draft?.size || worldSave.disabled) return;
    view.saving = true;
    worldGroups.inert = true;
    updateWorldToolbar(view);
    worldMessage('');
    try {
        const changes = Object.fromEntries(Array.from(view.draft, ([key, {before,value}]) => [key, {before,value}]));
        const base = view.draft;
        const result = await api('servers/' + view.id + '/save',
            {kind:'game', preset:view.preset, difficulty:view.difficulty, customize:view.customize, changes});
        base.clear();
        if (worldView === view && selected === view.id) {
            const details = await api('servers/' + view.id + '/details');
            if (worldView === view && selected === view.id) {
                document.querySelector('#general select[name=GameSettingsPreset]').value = details.host.GameSettingsPreset || '';
                loadWorldSettings(view.id, details);
                notice(result.message, 'success');
            }
        }
    } catch(error) {
        if (worldView === view) worldMessage(error.message);
    } finally {
        view.saving = false;
        if (worldView?.id === view.id) worldView.saving = false;
        worldGroups.inert = Boolean(worldView?.saving);
        updateWorldToolbar(view);
        if (worldView !== view && worldView?.id === view.id) updateWorldToolbar(worldView);
    }
};
