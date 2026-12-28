'use strict';

const itemsPageSize = 60;
let itemCatalog;
let itemTarget;
let itemChoice;
let itemLimit;
let itemSending = false;


function resetItems() {
    itemTarget = itemChoice = null;
    itemSending = false;
    byId('item-dialog').close();
}

function openItems(steamId, name) {
    if (!selected || byId('item-dialog').open) return;
    itemTarget = {server: selected, generation, steamId, name};
    itemChoice = null;
    itemLimit = itemsPageSize;
    byId('item-form').reset();
    byId('item-recipient').textContent = name || steamId;
    copyStatus('item-status', '');
    byId('item-dialog').showModal();
    renderItemAvailability();
    if (steamId) byId('item-search').focus();
}

function objectVariant(prefab) {
    const tier = prefab.match(/(?:^|_)T0?(\d+)(?:_|$)/)?.[1];
    const kind = prefab.includes('_Book_') ? 'Libro de investigación' :
        /_(Shattered|Broken)(_|$)/i.test(prefab) ? 'Arma destrozada' :
        prefab.includes('_Unique_') ? 'Arma legendaria' :
        prefab.includes('_Legendary_') ? 'Arma ancestral' :
        prefab.startsWith('Item_Jewel_') ? 'Joya' : '';
    return [kind, tier && 'Nivel ' + tier].filter(Boolean).join(' · ');
}

async function loadItemCatalog() {
    const target = itemTarget;
    if (!target?.steamId) return;
    byId('item-count').textContent = 'Cargando objetos…';
    byId('item-list').replaceChildren();
    try {
        itemCatalog ??= api('items').then(items => items.map(item => ({
            ...item, variant: objectVariant(item.prefab),
            search: searchKey(item.name + ' ' + objectVariant(item.prefab) + ' ' + item.prefab.replace(/_T0(\d)/, '_T$1') + ' ' + item.id),
        })));
        const items = await itemCatalog;
        if (itemTarget === target && byId('item-dialog').open) renderItemList(items);
    } catch (error) {
        itemCatalog = null;
        if (itemTarget === target) byId('item-count').textContent = error.message;
    }
}

function renderItemList(items, resetScroll = true) {
    const words = searchKey(byId('item-search').value).trim().split(/\s+/).filter(Boolean);
    const results = items.filter(item => words.every(word => item.search.includes(word)));
    byId('item-count').textContent = results.length
        ? results.length + (results.length === 1 ? ' objeto' : ' objetos')
        : 'No hay objetos que coincidan.';
    const list = byId('item-list');
    list.replaceChildren(...results.slice(0, itemLimit).map(item => {
        const row = document.createElement('li');
        const label = document.createElement('label');
        const input = document.createElement('input');
        input.type = 'radio';
        input.name = 'object';
        input.value = item.id;
        input.checked = item.id === itemChoice?.id;
        input.onchange = () => {
            itemChoice = item;
            copyStatus('item-status', '');
            renderItemAvailability();
        };
        const name = document.createElement('span');
        name.textContent = item.name;
        if (item.variant) {
            name.append(playerElement('small', item.variant));
        }
        label.append(input, name);
        label.title = item.prefab;
        row.append(label);
        return row;
    }));
    if (resetScroll) list.scrollTop = 0;
    byId('item-more').hidden = results.length <= itemLimit;
}

function renderItemAvailability() {
    if (!itemTarget || !byId('item-dialog').open) return;
    const {ready, needsConfirmation} = renderPlayerPlugin(itemTarget, 'item', renderItemAvailability);
    const player = playerSnapshot?.players.find(entry => entry.id === itemTarget.steamId)?.player;
    const fields = byId('item-fields');
    const wasHidden = fields.hidden;
    fields.hidden = false;
    fields.disabled = itemSending;
    if (wasHidden) loadItemCatalog();

    byId('item-selected').textContent = itemChoice
        ? [itemChoice.name, itemChoice.variant].filter(Boolean).join(' · ')
        : 'Seleccioná un objeto.';
    const send = byId('item-give');
    send.hidden = needsConfirmation;
    send.disabled = itemSending || !itemChoice || !ready || !player || player.online === false;
    send.textContent = itemSending ? 'Entregando…' : 'Dar objeto';
    if (ready && player?.online === false && !itemSending) {
        copyStatus('item-status', 'El jugador debe estar conectado para recibir objetos.', true);
    }
    byId('item-close').disabled = itemSending;
}

function initItems() {
    const dialog = byId('item-dialog');
    byId('item-fields').hidden = true;
    byId('item-close').onclick = () => dialog.close();
    dialog.oncancel = event => { if (itemSending) event.preventDefault(); };
    dialog.onclose = () => {
        if (dialog.open) return;
        itemTarget = itemChoice = null;
        byId('item-fields').hidden = true;
    };
    byId('item-search').oninput = async () => {
        itemLimit = itemsPageSize;
        const target = itemTarget;
        const items = await itemCatalog?.catch(() => null);
        if (items && itemTarget === target) renderItemList(items);
    };
    byId('item-search').onkeydown = event => {
        if (event.key === 'ArrowDown') {
            event.preventDefault();
            byId('item-list').querySelector('input')?.focus();
        }
        if (event.key === 'Enter') {
            event.preventDefault();
            const first = byId('item-list').querySelector('input');
            if (first) { first.click(); first.focus(); }
        }
    };
    byId('item-more').onclick = async () => {
        itemLimit += itemsPageSize;
        const items = await itemCatalog?.catch(() => null);
        if (items && dialog.open) renderItemList(items, false);
    };
    byId('item-form').onsubmit = async event => {
        event.preventDefault();
        const target = itemTarget;
        if (!target?.steamId || !itemChoice || byId('item-give').disabled) return;
        const item = itemChoice.id;
        const amount = byId('item-amount').valueAsNumber;
        itemSending = true;
        copyStatus('item-status', '');
        renderItemAvailability();
        try {
            const {message} = await api('servers/' + target.server + '/give-item', {
                steamId: target.steamId, item, amount,
            });
            if (itemTarget === target) {
                copyStatus('item-status', message);
            }
        } catch (error) {
            if (itemTarget === target) copyStatus('item-status', error.message, true);
        } finally {
            if (itemTarget === target) {
                itemSending = false;
                renderItemAvailability();
            }
        }
    };
}

