<script lang="ts">
  import { onMount, onDestroy } from 'svelte';
  import { isLocking, filteredNotes, selectedNoteId, selectedNote, selectNote, clearSelection, notes, settings } from '../stores/appStore';
  import { noteService, searchService, syncService } from '../services';
  import { lockApplication } from '../services/lockService';
  import { _ } from 'svelte-i18n';
  import { DRAWING_LANGUAGE } from '../utils/drawingNote';
  import { saveOpenNote } from '../utils/saveOpenNote';
  import { toast } from '../utils/toast.svelte';
  import type { KeyboardShortcut } from '../types';

  export let onNewNote: () => void;
  export let onOpenSettings: () => void;
  export let onFocusSearch: () => void;
  export let onOpenShortcutsHelp: () => void;
  export let onOpenRecycleBin: () => void;
  export let onOpenCommandPalette: (() => void) | undefined = undefined;

  function matchesShortcut(event: KeyboardEvent, shortcut: KeyboardShortcut | undefined): boolean {
    // Null check - shortcut might be undefined
    if (!shortcut || !shortcut.key) return false;

    // On Mac, support both Cmd (metaKey) and Ctrl (ctrlKey) as "Ctrl"
    // On Windows/Linux, just use Ctrl (ctrlKey)
    const hasCtrl = event.metaKey || event.ctrlKey;
    const hasAlt = event.altKey;
    const hasShift = event.shiftKey;

    // For multi-modifier support, ALL modifiers must match exactly
    // Ctrl+N should NOT match Ctrl+Alt+N
    const ctrlMatches = (shortcut.ctrl === true) === hasCtrl;
    const altMatches = (shortcut.alt === true) === hasAlt;
    const shiftMatches = (shortcut.shift === true) === hasShift;

    if (!ctrlMatches || !altMatches || !shiftMatches) {
      return false;
    }

    // Check key matches (case insensitive)
    return event.key.toLowerCase() === shortcut.key.toLowerCase();
  }

  function handleKeydown(event: KeyboardEvent) {
    if ($isLocking) return;

    // Don't trigger shortcuts when typing in inputs/textareas
    const target = event.target as HTMLElement;
    const isEditing = target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.isContentEditable;

    // Command palette (Ctrl+Shift+P) - always available, even when editing
    if ((event.metaKey || event.ctrlKey) && event.shiftKey && event.key.toLowerCase() === 'p') {
      event.preventDefault();
      if (onOpenCommandPalette) {
        onOpenCommandPalette();
      }
      return;
    }

    const shortcuts = $settings.keyboardShortcuts;
    if (!shortcuts) return;

    // Global shortcuts (work even when editing for some)
    if (matchesShortcut(event, shortcuts.focusSearch)) {
      event.preventDefault();
      onFocusSearch();
      return;
    }

    if (matchesShortcut(event, shortcuts.newNote)) {
      event.preventDefault();
      onNewNote();
      return;
    }

    if (matchesShortcut(event, shortcuts.lockApp)) {
      event.preventDefault();
      void lockApplication();
      return;
    }

    if (matchesShortcut(event, shortcuts.openSettings)) {
      event.preventDefault();
      onOpenSettings();
      return;
    }

    if (matchesShortcut(event, shortcuts.showShortcuts)) {
      event.preventDefault();
      onOpenShortcutsHelp();
      return;
    }

    // Open recycle bin
    if (matchesShortcut(event, shortcuts.openRecycleBin)) {
      event.preventDefault();
      onOpenRecycleBin();
      return;
    }

    // Copy note content
    if (matchesShortcut(event, shortcuts.copyNote)) {
      event.preventDefault();
      handleCopyNote();
      return;
    }

    // Escape closes the note, unless something else wants it: a dialog, a field such
    // as search or tags, or anything that has handled it already. In vim mode, that
    // includes the editor leaving insert mode.
    if (event.key === 'Escape' && $selectedNoteId && !event.defaultPrevented) {
      const inField = target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.tagName === 'SELECT';
      if (!inField && !document.querySelector('[role="dialog"]')) {
        event.preventDefault();
        clearSelection();
        return;
      }
    }

    // Don't process other shortcuts when editing
    if (isEditing) return;

    // Note list navigation - use customisable shortcuts
    // Also support vim-style j/k as fallback for navigation
    if (matchesShortcut(event, shortcuts.navigateDown) || event.key === 'j') {
      event.preventDefault();
      navigateNotes(1);
      return;
    }

    if (matchesShortcut(event, shortcuts.navigateUp) || event.key === 'k') {
      event.preventDefault();
      navigateNotes(-1);
      return;
    }

    // Open selected note (Enter by default)
    if (matchesShortcut(event, shortcuts.openNote) && !$selectedNoteId) {
      event.preventDefault();
      const firstNote = $filteredNotes[0];
      if (firstNote) {
        selectNote(firstNote.id);
      }
      return;
    }

    // Delete note
    if (matchesShortcut(event, shortcuts.deleteNote) && $selectedNoteId) {
      event.preventDefault();
      handleDelete();
      return;
    }

    // Pin/unpin note
    if (matchesShortcut(event, shortcuts.pinNote) && $selectedNoteId) {
      event.preventDefault();
      handleTogglePin();
      return;
    }
  }

  function navigateNotes(direction: number) {
    if ($filteredNotes.length === 0) return;

    const currentIndex = $filteredNotes.findIndex(n => n.id === $selectedNoteId);
    let newIndex: number;

    if (currentIndex === -1) {
      newIndex = direction > 0 ? 0 : $filteredNotes.length - 1;
    } else {
      newIndex = currentIndex + direction;
      if (newIndex < 0) newIndex = 0;
      if (newIndex >= $filteredNotes.length) newIndex = $filteredNotes.length - 1;
    }

    selectNote($filteredNotes[newIndex].id);
  }

  async function handleDelete() {
    if (!$selectedNoteId) return;
    try {
      const noteId = $selectedNoteId;
      // Or what was drawn a moment ago would come back in a note of its own
      if (!(await saveOpenNote())) return;
      await noteService.deleteNote(noteId);
      clearSelection();

      // Reload all notes to refresh the UI
      const allNotes = await noteService.getNotesForList($settings.sortOrder);
      notes.set(allNotes);
      searchService.indexNotes(allNotes);
    } catch (error) {
      console.error('Failed to delete note:', error);
    }
  }

  async function handleTogglePin() {
    if (!$selectedNoteId) return;
    try {
      await noteService.togglePin($selectedNoteId);

      // Reload all notes to refresh the UI
      const allNotes = await noteService.getNotesForList($settings.sortOrder);
      notes.set(allNotes);
      searchService.indexNotes(allNotes);

      // Trigger background sync so pin state syncs to other devices
      if ($settings.syncEnabled) {
        syncService.syncNow();
      }
    } catch (error) {
      console.error('Failed to toggle pin:', error);
    }
  }

  async function handleCopyNote() {
    // The text of a drawing is only where its pages are
    if (!$selectedNote || $selectedNote.syntaxLanguage === DRAWING_LANGUAGE) return;

    try {
      await navigator.clipboard.writeText($selectedNote.content);
      toast.success($_('editor.noteCopied'));
    } catch (error) {
      console.error('Failed to copy note:', error);
      // Fallback for older browsers
      try {
        const textArea = document.createElement('textarea');
        textArea.value = $selectedNote.content;
        textArea.style.position = 'fixed';
        textArea.style.left = '-999999px';
        document.body.appendChild(textArea);
        textArea.select();
        const copied = document.execCommand('copy');
        document.body.removeChild(textArea);
        if (copied) toast.success($_('editor.noteCopied'));
      } catch (fallbackError) {
        console.error('Failed to copy note (fallback):', fallbackError);
      }
    }
  }

  onMount(() => {
    window.addEventListener('keydown', handleKeydown);
  });

  onDestroy(() => {
    window.removeEventListener('keydown', handleKeydown);
  });
</script>
