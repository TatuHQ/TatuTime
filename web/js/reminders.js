// web/js/reminders.js — member-facing timesheet reminder preferences.

import { $, clearFormError, showFormError, singleFlight } from './dom.js';
import { api } from './api.js';

export async function openReminders() {
    const prefs = await api.get('/me/reminders');
    $('reminders-mode').value = prefs.mode || 'off';
    $('reminders-weekday').value = prefs.weekday || 'monday';
    syncReminderWeekday();
    clearFormError($('reminders-error'));
    $('reminders-dialog').showModal();
}

export async function saveReminders() {
    const mode = $('reminders-mode').value;
    const weekday = mode === 'weekly' ? $('reminders-weekday').value : null;
    if (mode === 'weekly' && !weekday) {
        showFormError($('reminders-error'), new Error('Choose a weekday for a weekly reminder.'));
        return;
    }
    return singleFlight($('reminders-save'), async () => {
        try {
            await api.put('/me/reminders', { mode, weekday });
            $('reminders-dialog').close();
        } catch (err) {
            showFormError($('reminders-error'), err);
        }
    });
}

function syncReminderWeekday() {
    const group = $('reminders-weekday-group');
    group.hidden = $('reminders-mode').value !== 'weekly';
    $('reminders-weekday').disabled = group.hidden;
}

$('reminders-open').addEventListener('click', () => openReminders().catch((err) => {
    $('reminders-error').textContent = err.message;
    $('reminders-error').hidden = false;
}));

$('reminders-form').addEventListener('submit', (event) => {
    event.preventDefault();
    saveReminders();
});

$('reminders-cancel').addEventListener('click', () => $('reminders-dialog').close());

$('reminders-mode').addEventListener('change', syncReminderWeekday);

let hashTries = 0;
async function openFromHash() {
    if (location.hash !== '#reminders') return;
    if ($('account').hidden) {
        if (hashTries++ < 20) setTimeout(() => openFromHash().catch(() => { }), 500);
        return;
    }
    hashTries = 0;
    await openReminders();
    location.hash = '';
}

window.addEventListener('hashchange', () => { openFromHash().catch(() => { }); });
document.addEventListener('DOMContentLoaded', () => { setTimeout(() => { openFromHash().catch(() => { }); }, 300); });
