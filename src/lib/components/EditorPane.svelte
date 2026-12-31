<script lang="ts">
  import { onMount, onDestroy, afterUpdate, tick } from 'svelte';
  import { _ } from 'svelte-i18n';
  import { arrivedAttachments, coveredBy, selectedNote, selectedNoteId, clearSelection, notes, remoteNoteUpdate, settings, isDraftMode, exitDraftMode, searchQuery, selectNote, isContentOnlyUpdate, refreshEditorTagsSignal, isLocked } from '../stores/appStore';
  import { updateNoteInStore, updateNoteInStoreAndSearch, reloadNotesAfterConflict, removeNoteFromStoreAndSearch, addNoteToStoreAndSearch } from '../stores/storeHelpers';
  import { noteService, tagService, attachmentService, syncService, syncRepository } from '../services';
  import { isInConflict } from '../services/syncRepository';
  import { lock } from '../services/initService';
  import { isApplicationLockedError } from '../errors';
  import { EDITOR_AUTOSAVE_DELAY_MS } from '../constants';
  import { formatDateTime } from '../utils/dateFormat';
  import { formatShortcutForTooltip, matchesShortcut } from '../utils/keyboardShortcuts';
  import type { RemoteNoteUpdate } from '../stores/appStore';
    import type { Attachment, CodeEditorRef, HighlightJsInstance, DecryptedNote } from '../types';
  import VersionHistoryModal from './VersionHistoryModal.svelte';
  import { registerPendingSave, tellOnceUnlocked } from '../utils/pendingSave';
  import { createSaveQueue, EditorSession } from '../utils/editorSession';
  import type { EditorState } from '../utils/editorSession';
  import { drawingErrorKey, OpenDrawing, PLACE } from '../utils/drawingFlow';
  import { focusDrawing } from '../utils/focusDrawing';
  import { newDrawing } from '../../../ink/src';
  import type { EditorHooks } from '../utils/drawingFlow';
  import { loadDrawing } from '../services/inkService';
  import { translate } from '../utils/translate';
  import type { Drawing } from '../../../ink/src';
  import type DrawingNoteEditor from './DrawingNoteEditor.svelte';
  import type { DrawingNoteLost } from './DrawingNoteEditor.svelte';
  import InkCanvasModal from './InkCanvasModal.svelte';
  import AttachmentPreviewModal from './AttachmentPreviewModal.svelte';
  import ConflictResolutionModal from './ConflictResolutionModal.svelte';
  import ConfirmModal from './ConfirmModal.svelte';
  import { getPreviewHtml } from '../utils/markdownPreview';
  import { noteTypes } from '../utils/syntaxLanguages';
  import { DRAWING_LANGUAGE, isOnlyPages, readDrawingNote } from '../utils/drawingNote';
  import { toast } from '../utils/toast.svelte';
  import { resolveAttachmentPreviews } from '../utils/attachmentPreviewResolver';
  import { copyToClipboard, exportAsFile, printNote } from '../utils/noteExport';
  import { dropzone } from '../actions';
  import { EditorFooter, EditorToolbar, EditorContent, AttachmentsPanel, NoteInfoModal, MobileAttachmentsModal } from './editor';
  import ColorPickerModal from './ColorPickerModal.svelte';
  import { getColorHex, hexWithOpacity } from '../services/colorService';

  export let onBackToList: (() => void) | undefined = undefined;
  export let forceMobileLayout: boolean = false;

  // Expose close method for external callers (e.g., Header back button)
  export function close() {
    handleClose();
  }

  let content = '';
  let tags: string[] = [];
  let attachments: Attachment[] = [];
  let isEditing = false;

  /**
   * Handle closing the editor and returning to the note list.
   * IMPORTANT: Navigation happens IMMEDIATELY for instant feedback.
   * Save operations run in the background and complete even after component unmounts.
   */
  function handleClose() {
    // Exit draft mode if active
    if ($isDraftMode) {
      exitDraftMode();
    }

    // Set content-only update flag so NoteList doesn't trigger full search
    // Only do this on mobile where we're navigating back to the list
    if (session && hasContentChanged && onBackToList) {
      isContentOnlyUpdate.set(true);
    }

    // Before the selection goes, and with it what the editor holds
    leaveNote();

    // Clear selection state
    clearSelection();

    // NAVIGATE IMMEDIATELY - this gives instant visual feedback
    if (onBackToList) {
      onBackToList();
    }
  }

  // Handle clicking on a tag to search for it
  function handleTagClick(tag: string) {
    searchQuery.set(`#${tag}`);
  }

  // Handle clicking on a note link to navigate to that note
  function handleNoteLinkClick(noteId: string) {
    // Leaving a note saves it
    selectNote(noteId);
  }

  let saveTimeout: number | null = null;
  /** The open note and what it was loaded from. Null in draft mode. */
  let session: EditorSession | null = null;
  /** How the pages of the open note are written, if it is a Drawing note */
  let pageHooks: EditorHooks | null = null;
  let onPageLost: DrawingNoteLost | undefined;
  let drawingNote: DrawingNoteEditor | null = null;
  let isDestroyed = false;
  /** Every write the editor makes to a note, one after the other */
  const inOrder = createSaveQueue();
  let language: string = 'plain';
  let wordWrap: boolean = true;
  let showPreview: boolean = false;
  let availableTags: string[] = [];
  let isUploading: boolean = false;
  let previousNoteId: string | null = null;
  let isDraggingFile: boolean = false;
  let isAttachmentsExpanded: boolean = false;
  let codeEditor: CodeEditorRef | null = null; // Reference to CodeEditor component
  let showInfoModal: boolean = false;
  let showVersionHistory: boolean = false;
  let showAttachmentsModal: boolean = false; // Mobile: show attachments in modal
  let showColorPicker: boolean = false;
  let showDeleteConfirm: boolean = false;
  /** Whether the open page couldn't be saved, so that the bin won't have all of the note */
  let deleteLosesPage: boolean = false;
  let attachmentToDelete: Attachment | null = null;
  let hasContentChanged: boolean = false; // Track if content modified since note loaded
  let isDarkMode: boolean = false; // Track if dark mode is active (updated via MutationObserver)
  let editorMode: 'raw' | 'wysiwyg' = 'raw'; // Editor mode for markdown notes
  let syncEnabled: boolean = false; // Track if sync is enabled

  // Conflict resolution state
  let hasConflict: boolean = false;
  let showConflictModal: boolean = false;

  // Track blob URLs for cleanup
  let blobUrls: Set<string> = new Set();

  /**
   * Revoke all blob URLs to prevent memory leaks.
   * Called when switching notes or when component is destroyed.
   */
  function revokeBlobUrls(): void {
    for (const url of blobUrls) {
      URL.revokeObjectURL(url);
    }
    blobUrls.clear();
  }

  // Attachment preview state
  let previewAttachment: Attachment | null = null;

  // Lazy load highlight.js when preview is shown
  $: if (showPreview && !highlightJsLoaded && !loadingHighlightJs) {
    loadHighlightJs();
  }

  // Compute preview HTML (pass all notes for wiki-link resolution)
  $: previewHtml = showPreview ? getPreviewHtml(content, language, {
    attachments,
    openLinksInNewTab: $settings.openLinksInNewTab ?? true,
    hljs,
    loadingText: $_('editor.status.loading'),
    notes: $notes,
  }) : '';

  // Check if preview is available for current language
  $: canPreview = language === 'markdown' || language === 'html' || language === 'xml';

  $: isDrawingNote = language === DRAWING_LANGUAGE;
  // The pages have a list of their own
  $: pageIds = new Set(isDrawingNote ? readDrawingNote(content).pages.map(page => page.attachmentId.toLowerCase()) : []);
  $: listedAttachments = attachments.filter(({ id }) => !pageIds.has(id.toLowerCase()));

  // Read-only mode: note is archived or locked
  $: isReadOnly = !!$selectedNote?.archived || !!$selectedNote?.locked;

  // Banner message for read-only mode
  $: readOnlyBanner = $selectedNote?.archived
    ? $_('editor.readOnly.archivedBanner')
    : $selectedNote?.locked
      ? $_('editor.readOnly.lockedBanner')
      : undefined;

  // HTML/XML previews render in a sandboxed iframe, never in the app's document
  $: useIframePreview = language === 'html' || language === 'xml';

  // Compute note statistics
  $: noteStats = {
    characters: content.length,
    charactersNoSpaces: content.replace(/\s/g, '').length,
    words: content.trim().split(/\s+/).filter(s => s.length > 0).length,
    lines: content.split('\n').length,
    tags: tags.length,
    attachments: attachments.length,
  };

  // Format keyboard shortcuts for display
  $: shortcuts = $settings.keyboardShortcuts;
  $: copyNoteShortcut = formatShortcutForTooltip(shortcuts?.copyNote);
  $: noteInfoShortcut = formatShortcutForTooltip(shortcuts?.noteInfo);
  $: versionHistoryShortcut = formatShortcutForTooltip(shortcuts?.versionHistory);

  // Reactive date formatting stores
  $: createdAtFormatted = $selectedNote ? formatDateTime($selectedNote.createdAt) : null;
  $: modifiedAtFormatted = $selectedNote ? formatDateTime($selectedNote.modifiedAt) : null;

  // Lazy-loaded highlight.js for syntax highlighting
  let hljs: HighlightJsInstance | null = null;
  let loadingHighlightJs = false;
  let highlightJsLoaded = false;

  async function loadHighlightJs() {
    if (highlightJsLoaded || loadingHighlightJs) return;

    loadingHighlightJs = true;
    try {
      const syntaxHighlighter = await import('../utils/syntaxHighlighter');
      hljs = syntaxHighlighter.getHljsInstance();

      // Preload enabled syntax languages (filter out 'calc' which is a custom Jottery mode, not an hljs language)
      if ($settings.enabledSyntaxLanguages) {
        const hljsLanguages = $settings.enabledSyntaxLanguages.filter(lang => lang !== 'calc');
        await syntaxHighlighter.preloadLanguages(hljsLanguages);
      }

      highlightJsLoaded = true;
    } catch (error) {
      console.error('Failed to load syntax highlighter:', error);
    } finally {
      loadingHighlightJs = false;
    }
  }

  $: availableLanguages = noteTypes($settings.enabledSyntaxLanguages, {
    plain: $_('editor.plainText'),
    drawing: $_('drawingNote.typeName'),
  });

  // Update available tags when notes change
  $: availableTags = tagService.getAllTags($notes);

  // Track current theme based on DOM class
  let currentTheme: 'light' | 'dark' = 'light';

  // Compute note background color based on theme
  $: noteBackgroundColor = $selectedNote?.color ? getColorHex($selectedNote.color, currentTheme) : undefined;

  // Check for sync conflicts when note changes
  async function checkForConflict(noteId: string) {
    if (!$settings.syncEnabled) {
      hasConflict = false;
      return;
    }
    try {
      const syncMeta = await syncRepository.getNoteSyncMetadata(noteId);
      hasConflict = isInConflict(syncMeta) && !!syncMeta?.conflictData;
    } catch {
      hasConflict = false;
    }
  }

  // Reactive conflict check when selected note changes
  $: if ($selectedNote?.id) {
    checkForConflict($selectedNote.id);
  } else {
    hasConflict = false;
  }

  // Handler to open conflict resolution modal
  async function handleResolveConflict() {
    if ($selectedNote?.id) {
      // The modal shows what's stored, so that has to include what was just typed
      await handleSave();
      showConflictModal = true;
    }
  }

  // Handler when conflict is resolved
  async function handleConflictResolved() {
    hasConflict = false;
    showConflictModal = false;
    if ($selectedNote) {
      await reloadNotesAfterConflict($selectedNote.id, $settings.sortOrder);
    }
  }

  /** What the session of the open note reads and writes: the editor itself */
  const liveView = {
    read: (): EditorState => ({ content, tags, attachments, syntaxLanguage: language, wordWrap, showPreview }),
    write: (state: EditorState) => {
      content = state.content;
      tags = [...state.tags];
      attachments = [...state.attachments];
      language = state.syntaxLanguage;
      wordWrap = state.wordWrap;
    },
  };

  function cancelAutosave() {
    if (saveTimeout) {
      clearTimeout(saveTimeout);
      saveTimeout = null;
    }
  }

  function applyRemoteNoteUpdate(update: RemoteNoteUpdate) {
    const note = $selectedNote;
    if (!session || !note || session.noteId !== note.id || !update.ids.includes(note.id)) return;

    if (update.resolved) {
      cancelAutosave();
      session.replaceWith(note);
    } else {
      // A save may be under way, so what is unsaved can only be told once it has ended
      void handleSave({ refresh: true });
    }
  }

  $: if ($remoteNoteUpdate) {
    applyRemoteNoteUpdate($remoteNoteUpdate);
  }

  // Watch for note selection changes
  $: if ($selectedNote) {
    // If in draft mode, ignore note selection changes
    if ($isDraftMode) {
      // Do nothing - draft mode takes priority
    } else {
      const noteChanged = previousNoteId !== $selectedNote.id;

      // Only reset local state when switching to a different note
      // Don't reset when the same note is reloaded (e.g., after save)
      if (noteChanged) {
        // Revoke blob URLs from previous note's preview to prevent memory leaks
        revokeBlobUrls();

      // Exit draft mode if we were in it
      if ($isDraftMode) {
        exitDraftMode();
      }

      // Keep what the previous note holds. No sync, as that follows below.
      leaveNote({ triggerSync: false });

      content = $selectedNote.content;
      tags = [...$selectedNote.tags];
      attachments = [...$selectedNote.attachments];
      language = $selectedNote.syntaxLanguage || 'plain';
      wordWrap = $selectedNote.wordWrap ?? true;
      showPreview = $selectedNote.showPreview ?? false;
      session = new EditorSession($selectedNote, liveView);
      openPages(session);
      isEditing = true;
      hasContentChanged = false; // Reset change tracking for new note


      // Focus the editor after switching notes
      setTimeout(() => {
        if (codeEditor && !showPreview) {
          codeEditor.focus();
        }
      }, 10);

      // Trigger sync when switching notes (flush immediately since navigating away)
      if (previousNoteId) {
        triggerBackgroundSync(true);
      }
      } else {
        // Same note reloaded (from sync), not resetting state
      }

      previousNoteId = $selectedNote.id;
    }
  } else if (!$isDraftMode) {
    // Closing the editor. Whatever closed it may have left the note already.
    leaveNote();
    previousNoteId = null;

    content = '';
    tags = [];
    attachments = [];
    language = 'plain';
    wordWrap = true;
    showPreview = false;
    isEditing = false;
    hasContentChanged = false; // Reset change tracking
  }

  // The title was edited from the note list, which changes the tags. Once for each time.
  let tagsRefreshed = $refreshEditorTagsSignal;
  $: if ($refreshEditorTagsSignal !== tagsRefreshed) {
    tagsRefreshed = $refreshEditorTagsSignal;
    if (session && $selectedNote?.id === session.noteId) {
      session.follow($selectedNote);
    }
  }

  /**
   * Trigger background sync without blocking UI
   * @param flush - If true, syncs immediately (for navigation/closing). Default: debounces for 30s.
   */
  function triggerBackgroundSync(flush = false) {
    syncService.triggerBackgroundSync(flush);
  }

  /** Show a note as just stored in the list and search. Only from within `inOrder`. */
  function publish(note: DecryptedNote, by: EditorSession | null) {
    updateNoteInStoreAndSearch(note);
    if (!by || by !== session) {
      // Who saved it has left it, but it may be open again, here or in another editor
      remoteNoteUpdate.set({ ids: [note.id] });
    }
  }

  /**
   * The note was gone, or was locked or archived elsewhere, and what was typed is in a new
   * one: show that in its place. The editor stays as it is, so typing can go on. A note
   * that is still there stays in the list, as it is now. Only from within `inOrder`.
   */
  async function publishInPlaceOf(oldId: string, note: DecryptedNote, isOpen: boolean): Promise<void> {
    addNoteToStoreAndSearch(note);
    if (isOpen && $selectedNoteId === oldId) {
      previousNoteId = note.id;
      selectNote(note.id);
    }
    try {
      const old = await noteService.getNote(oldId);
      if (old) updateNoteInStoreAndSearch(old);
      else removeNoteFromStoreAndSearch(oldId);
    } catch (error) {
      // What was typed is safe, and the list has the old note as it was
      console.error('[EditorPane] Error reading the note that was left:', error);
    }
  }

  /** Save what a session holds, if any of it is unsaved. Only from within `inOrder`. */
  async function saveSession(saving: EditorSession, { refresh = false } = {}): Promise<void> {
    if (saving === session) cancelAutosave();
    const { noteId } = saving;
    try {
      const saved = refresh ? await saving.refresh() : await saving.save();
      if (saved) {
        if (saved.isNew) await publishInPlaceOf(noteId, saved.note, saving === session);
        else publish(saved.note, saving);
        triggerBackgroundSync();
      }
    } finally {
      // Also after a failure, which can follow a conflict
      if (saving === session) void checkForConflict(saving.noteId);
    }
  }

  /**
   * The editor is about to show something else, or to go. What it holds is saved in the
   * background, and kept as a version if it was edited.
   */
  function leaveNote({ triggerSync = true } = {}): void {
    cancelAutosave();
    const leaving = session;
    if (!leaving) return;

    leaving.detach();
    session = null;
    const isDrawing = openDrawing?.session === leaving;
    if (isDrawing) {
      drawingModal?.saveNow().then(closeDrawing, () => {
        // The canvas stays open and says why
      });
    }

    // First, so that the version kept has it. If it fails, `onPageLost` hears of it.
    const page = drawingNote?.hasUnsaved() ? drawingNote.saveNow().catch(() => {}) : null;

    if (!hasContentChanged && !leaving.hasUnsaved && !isDrawing && !page) {
      if (triggerSync) triggerBackgroundSync(true);
      return;
    }

    hasContentChanged = false;
    const keep = () => inOrder(async () => {
      try {
        await saveSession(leaving);
        await noteService.keepClosingVersion(leaving.noteId);
        // That may have given it a new version number
        const note = await noteService.getNote(leaving.noteId);
        if (note) updateNoteInStore(note);
        if (triggerSync) triggerBackgroundSync(true);
      } catch (error) {
        console.error('[EditorPane] Error during background save:', error);
        if (leaving.hasUnsaved) tellOnceUnlocked(translate('editor.saveFailed'));
      }
    });
    // Not from within `inOrder`, which the page waits for too
    if (page) void page.then(keep);
    else void keep();
  }

  /** Save what is unsaved, and wait for any save already under way */
  async function handleSave(options: { refresh?: boolean } = {}): Promise<void> {
    cancelAutosave();
    const saving = session;
    try {
      await inOrder(async () => {
        if (saving) await saveSession(saving, options);
      });
    } catch (error) {
      console.error('Failed to save note:', error);
      // If the master key was cleared between edit and save (e.g. the
      // persist-session window elapsed), the repository throws
      // ApplicationLockedError. Without this branch the editor stays
      // mounted and subsequent keystrokes silently fail to persist.
      if (isApplicationLockedError(error)) {
        lock();
        isLocked.set(true);
      } else {
        tellOnceUnlocked(translate('editor.saveFailed'));
      }
    }
  }

  /**
   * Save the page being drawn before something happens to the whole note. Returns false if
   * that failed: the canvas still has it, and the user is told why nothing happened.
   */
  async function isPageSaved({ isToldElsewhere = false } = {}): Promise<boolean> {
    try {
      await drawingNote?.saveNow();
      return true;
    } catch (error) {
      if (!isToldElsewhere) toast.error($_(drawingErrorKey(error)));
      return false;
    }
  }

  /**
   * Change a note other than through the editor: what was typed is saved first, and no
   * save runs meanwhile
   */
  async function changeNote(noteId: string, change: () => Promise<unknown>): Promise<void> {
    await inOrder(async () => {
      if (session?.noteId === noteId) await saveSession(session);
      await change();
      const updatedNote = await noteService.getNote(noteId);
      if (updatedNote) {
        updateNoteInStoreAndSearch(updatedNote);
        if (session?.noteId === noteId) session.follow(updatedNote);
      }
    });
  }

  async function handleInput() {
    hasContentChanged = true;

    // Auto-save after 1 second of no typing
    if ($selectedNote) {
      cancelAutosave();
      saveTimeout = window.setTimeout(handleSave, EDITOR_AUTOSAVE_DELAY_MS);
    }
  }

  async function handleTogglePin() {
    if (!$selectedNote) return;
    try {
      const noteId = $selectedNote.id;
      await changeNote(noteId, () => noteService.togglePin(noteId));

      // Trigger background sync so pin state syncs to other devices
      triggerBackgroundSync();

      // selectedNote will automatically update from the derived store
    } catch (error) {
      console.error('Failed to toggle pin:', error);
    }
  }

  async function handleArchive() {
    if (!$selectedNote || !(await isPageSaved()) || !$selectedNote) return;
    try {
      const noteId = $selectedNote.id;
      const isArchived = $selectedNote.archived;

      if (isArchived) {
        // Unarchive
        await changeNote(noteId, () => noteService.unarchiveNote(noteId));
        toast.success($_('archive.unarchived'));
        selectNote(noteId);
      } else {
        // Archive
        await changeNote(noteId, () => noteService.archiveNote(noteId));
        handleClose(); // Close editor and return to list
      }

      // Trigger background sync
      triggerBackgroundSync();
    } catch (error) {
      console.error('Failed to toggle archive:', error);
      toast.error($_($selectedNote.archived ? 'editor.actionFailed.unarchive' : 'editor.actionFailed.archive', { values: { error: error instanceof Error ? error.message : String(error) } }));
    }
  }

  async function handleLock() {
    if (!$selectedNote || !(await isPageSaved()) || !$selectedNote) return;
    try {
      const noteId = $selectedNote.id;
      const isLocked = $selectedNote.locked;

      if (isLocked) {
        // Unlock
        await changeNote(noteId, () => noteService.unlockNote(noteId));
        toast.success($_('editor.lock.unlocked'));
      } else {
        // Lock
        await changeNote(noteId, () => noteService.lockNote(noteId));
        toast.success($_('editor.lock.locked'));
      }

      // Trigger background sync
      triggerBackgroundSync();
    } catch (error) {
      console.error('Failed to toggle lock:', error);
      toast.error($_($selectedNote.locked ? 'editor.actionFailed.unlock' : 'editor.actionFailed.lock', { values: { error: error instanceof Error ? error.message : String(error) } }));
    }
  }

  async function requestDelete() {
    if (!$selectedNote) return;
    const { id } = $selectedNote;
    const isSaved = await isPageSaved({ isToldElsewhere: true });
    if ($selectedNote?.id !== id) return;
    deleteLosesPage = !isSaved;
    showDeleteConfirm = true;
  }

  async function handleDelete() {
    showDeleteConfirm = false;

    if (!$selectedNote) {
      return;
    }

    try {
      const noteId = $selectedNote.id;
      // Or what was drawn would come back in a note of its own
      const isSaved = await isPageSaved({ isToldElsewhere: true });
      if ($selectedNote?.id !== noteId) return;
      if (!isSaved && !deleteLosesPage) {
        deleteLosesPage = true;
        showDeleteConfirm = true;
        return;
      }
      if (!isSaved) drawingNote?.discard();
      try {
        await noteService.deleteNote(noteId);
      } catch (error) {
        drawingNote?.discard(false);
        throw error;
      }
      handleClose(); // Clear selection and return to list on mobile

      // Remove note from store and search index
      removeNoteFromStoreAndSearch(noteId);

    } catch (error) {
      console.error('[EditorPane] Failed to delete note:', error);
      toast.error($_('editor.actionFailed.delete', { values: { error: error instanceof Error ? error.message : String(error) } }));
    }
  }

  async function handleLanguageChange(event: Event) {
    const target = event.target as HTMLSelectElement;
    const newLanguage = target.value as typeof language;

    // Its text would be out of sight in a drawing
    if (newLanguage === DRAWING_LANGUAGE && !isOnlyPages(content)) {
      target.value = language;
      toast.error($_('drawingNote.cannotConvert'));
      return;
    }

    if (isDrawingNote && newLanguage !== DRAWING_LANGUAGE) {
      const changing = session;
      const isSaved = await isPageSaved();
      if (session !== changing) return;
      if (!isSaved) {
        target.value = language;
        return;
      }
    }

    // If we're in preview mode and switching to a language that doesn't support preview,
    // exit preview mode first
    const newLanguageSupportsPreview = newLanguage === 'markdown' || newLanguage === 'html';
    if (showPreview && !newLanguageSupportsPreview) {
      showPreview = false;
    }

    language = newLanguage;
    handleInput();
  }

  function handleWordWrapToggle() {
    wordWrap = !wordWrap;
    handleInput();
  }

  function handleUndo() {
    if (codeEditor) {
      codeEditor.undo();
    }
  }

  function handleRedo() {
    if (codeEditor) {
      codeEditor.redo();
    }
  }

  function handlePreviewToggle() {
    showPreview = !showPreview;
    // Save immediately for preview toggle (no debounce)
    void handleSave();
  }

  function handleEditorModeChange(mode: 'raw' | 'wysiwyg') {
    editorMode = mode;
  }

  async function handleFileUpload(files: FileList) {
    if (!files || files.length === 0) return;

    isUploading = true;

    try {
      const newAttachments: Attachment[] = [];

      for (let i = 0; i < files.length; i++) {
        const file = files[i];

        // Validate file
        const validation = attachmentService.validateFile(file);
        if (!validation.valid) {
          toast.error(`${file.name}: ${validation.error}`);
          continue;
        }

        try {
          const attachment = await attachmentService.addAttachment(file);
          newAttachments.push(attachment);
        } catch (error) {
          console.error(`Failed to upload ${file.name}:`, error);
          toast.error($_('attachments.error.upload', { values: { name: file.name, error: error instanceof Error ? error.message : String(error) } }));
        }
      }

      if (newAttachments.length > 0) {
        attachments = [...attachments, ...newAttachments];
        handleInput(); // Trigger auto-save
      }
    } finally {
      isUploading = false;
    }
  }

  // The bin icon is small and easy to hit, and a removed file may be gone for good
  function requestDeleteAttachment(attachment: Attachment) {
    attachmentToDelete = attachment;
  }

  function confirmDeleteAttachment() {
    const attachment = attachmentToDelete;
    attachmentToDelete = null;
    if (attachment) {
      handleDeleteAttachment(attachment);
    }
  }

  async function handleDeleteAttachment(attachment: Attachment) {
    try {
      // Remove from attachments array
      attachments = attachments.filter(a => a.id !== attachment.id);

      // Delete from storage (this will happen when the note is saved)
      // We'll add cleanup in the noteService
      handleInput(); // Trigger auto-save
    } catch (error) {
      console.error('Failed to delete attachment:', error);
      toast.error($_('attachments.error.delete', { values: { error: error instanceof Error ? error.message : String(error) } }));
    }
  }

  // Show attachment preview
  function handlePreviewAttachment(attachment: Attachment) {
    previewAttachment = attachment;
  }

  // Close attachment preview
  function closeAttachmentPreview() {
    previewAttachment = null;
  }

  // Download attachment
  async function handleDownloadAttachment(attachment: Attachment) {
    try {
      await attachmentService.downloadAttachment(attachment);
    } catch (error) {
      console.error('Failed to download attachment:', error);
      toast.error(`${$_('attachments.error.download')}: ${error instanceof Error ? error.message : String(error)}`);
    }
  }

  async function handleCopy() {
    await copyToClipboard(content);
  }

  async function handleCopyLink() {
    if (!$selectedNote) return;

    // Format as markdown link with UUID
    // Format: [](link:UUID) - the title auto-populates when rendered
    const link = `[](link:${$selectedNote.id})`;

    try {
      await navigator.clipboard.writeText(link);
      toast.success($_('editor.linkCopied'));
    } catch (error) {
      console.error('Failed to copy link:', error);
      toast.error($_('editor.copyLinkFailed'));
    }
  }

  function handleExport() {
    if (!$selectedNote) return;

    exportAsFile({
      content,
      language,
      createdAt: $selectedNote.createdAt,
    });
  }

  async function handlePrintPdf() {
    if (!$selectedNote) return;

    const success = await printNote({
      content,
      language,
      createdAt: $selectedNote.createdAt,
      previewHtml,
      attachments,
    });

    if (!success) {
      toast.error($_('editor.printFailed'));
    }
  }

  async function handleDuplicate() {
    if (!$selectedNote || !(await isPageSaved()) || !$selectedNote) return;

    try {
      // Create a duplicate of the current note
      const newNote = await noteService.duplicateNote($selectedNote.id);

      // Get the decrypted version
      const decryptedNote = await noteService.getNote(newNote.id);
      if (!decryptedNote) {
        throw new Error('Failed to retrieve duplicated note');
      }

      // Add to notes store and search index
      addNoteToStoreAndSearch(decryptedNote);

      // Select the new note
      selectNote(decryptedNote.id);

      // Trigger background sync
      triggerBackgroundSync();

      toast.success($_('editor.noteDuplicated'));
    } catch (error) {
      console.error('Failed to duplicate note:', error);
      toast.error($_('editor.duplicateFailed'));
    }
  }

  function handleShowInfo() {
    showInfoModal = true;
  }

  async function handleShowVersionHistory() {
    // It shows what is stored, and may put an older version in its place
    if (await isPageSaved()) showVersionHistory = true;
  }

  function handleShowAttachments() {
    showAttachmentsModal = true;
  }

  function handleSetColor() {
    showColorPicker = true;
  }

  async function handleColorSelected(color: string | undefined) {
    if (!$selectedNote || $isDraftMode) return;

    try {
      const noteId = $selectedNote.id;
      await changeNote(noteId, () => noteService.updateNote(noteId, { color }));

      // Trigger background sync
      triggerBackgroundSync();

      toast.info($_(color ? 'editor.colorSet' : 'editor.colorRemoved'));
    } catch (error) {
      console.error('[EditorPane] Error updating note color:', error);
      toast.error($_('editor.errors.updateFailed'));
    }
  }

  /**
   * Handle pasting an image from clipboard
   * Creates an attachment and returns a markdown image reference
   */
  async function handleImagePaste(file: File): Promise<string | null> {
    // Validate file
    const validation = attachmentService.validateFile(file);
    if (!validation.valid) {
      toast.error(validation.error || 'Invalid file');
      return null;
    }

    try {
      // Create the attachment
      const attachment = await attachmentService.addAttachment(file);

      // Add to attachments array
      attachments = [...attachments, attachment];

      // Trigger auto-save
      handleInput();

      // Generate alt text from filename or fallback
      const altText = file.name ? file.name.replace(/\.[^/.]+$/, '') : 'pasted image';

      // Return markdown image reference using attachment ID
      // Format: ![alt text](attachment:uuid)
      return `![${altText}](attachment:${attachment.id})`;
    } catch (error) {
      console.error('Failed to create attachment from pasted image:', error);
      toast.error($_('attachments.error.paste', { values: { error: error instanceof Error ? error.message : String(error) } }));
      return null;
    }
  }

  /** The drawing on the canvas, and the note it was opened from, which may no longer be the open one */
  let openDrawing: { drawing: Drawing; target: OpenDrawing; session: EditorSession; isNew: boolean; failure?: unknown } | null = null;
  let drawingModal: InkCanvasModal | null = null;
  let editorContent: EditorContent | null = null;

  /** A note's editor as a drawing sees it, also after it was left. Used from within `inOrder`. */
  function drawingHooks(editing: EditorSession): EditorHooks {
    return {
      inOrder,
      flush: () => saveSession(editing, { refresh: true }),
      apply: note => {
        editing.follow(note);
        publish(note, editing);
        triggerBackgroundSync();
        // A version is kept as for any edit
        if (session === editing) hasContentChanged = true;
      },
      created: note => {
        if ($notes.some(({ id }) => id === note.id)) {
          publish(note, null);
        } else {
          addNoteToStoreAndSearch(note);
        }
        triggerBackgroundSync();
      },
    };
  }

  /** For the pages of the note just opened, whatever type it has now */
  function openPages(editing: EditorSession) {
    pageHooks = drawingHooks(editing);
    onPageLost = (drawing, target, reason) => {
      if (!target || isDestroyed || $isLocked || openDrawing) {
        tellOnceUnlocked(translate('ink.lostOnLock'));
        return;
      }
      // It has left the note, but can still be saved from a canvas of its own
      openDrawing = { drawing, target, session: editing, isNew: !target.attachment, failure: reason };
    };
  }

  /** Opens an empty canvas. The note gets a drawing once something is drawn and saved. */
  function handleInsertDrawing() {
    if (!session || isReadOnly || openDrawing) return;

    const place = { text: content, marked: editorContent?.textWith(PLACE) ?? content };
    openDrawing = {
      drawing: newDrawing('plain', null),
      target: new OpenDrawing(drawingHooks(session), session.noteId, { place }),
      session,
      isNew: true,
    };
  }

  async function handleEditDrawing(attachment: Attachment) {
    const editing = session;
    if (!editing || isReadOnly || openDrawing) return;

    try {
      const loaded = await loadDrawing(attachment);
      // Loading takes a moment, in which the note may have been left or locked
      if (session !== editing || isReadOnly || openDrawing) return;

      if (loaded.kind === 'drawing') {
        openDrawing = {
          drawing: loaded.drawing,
          target: new OpenDrawing(drawingHooks(editing), editing.noteId, { attachment, listed: attachments }),
          session: editing,
          isNew: false,
        };
      } else if (loaded.kind === 'missing') {
        toast.info($_('ink.notSynced'));
      } else if (loaded.kind === 'newer') {
        toast.info($_('ink.newer'));
      }
    } catch (error) {
      console.error('[EditorPane] Failed to open a drawing:', error);
      toast.error($_('editor.errors.loadingAttachment'));
    }
  }

  async function saveDrawing({ target }: NonNullable<typeof openDrawing>, drawing: Drawing): Promise<void> {
    const savedAs = await inOrder(() => target.save(drawing));
    if (savedAs === 'separate') {
      tellOnceUnlocked(translate('ink.keptSeparate'), 'info');
    } else if (savedAs === 'newNote') {
      tellOnceUnlocked(translate('ink.keptInNewNote'), 'info');
    }
  }

  async function closeDrawing() {
    const closed = openDrawing;
    openDrawing = null;
    // After the canvas has gone, which gives the focus to whatever had it before
    await tick();
    if (!closed || closed.session !== session) return;

    const focusText = () => editorContent?.focusText();
    const { attachment } = closed.target;
    const isShown = showPreview || editorMode === 'wysiwyg';
    if (attachment && isShown && attachments.some(({ id }) => id === attachment.id)) {
      focusDrawing(attachment.id, focusText);
    } else {
      focusText();
    }
  }

  // Handle drag state change for file drop zone
  function handleDragStateChange(isDragging: boolean) {
    isDraggingFile = isDragging;
  }

  function toggleAttachments() {
    isAttachmentsExpanded = !isAttachmentsExpanded;
  }

  // Palette commands that act on the open note. The palette only offers them while a
  // note is open.
  const textActions = ['togglePreview', 'toggleWordWrap', 'copyContent', 'exportNote', 'printNote'];
  const commandPaletteActions: Record<string, () => void> = {
    togglePreview: handlePreviewToggle,
    toggleWordWrap: handleWordWrapToggle,
    copyContent: handleCopy,
    copyLink: handleCopyLink,
    duplicateNote: handleDuplicate,
    exportNote: handleExport,
    printNote: handlePrintPdf,
    noteInfo: handleShowInfo,
    versionHistory: handleShowVersionHistory,
    deleteNote: requestDelete,
    lockNote: handleLock,
    setColor: handleSetColor,
    archiveNote: handleArchive,
  };

  function handleCommandPaletteAction(event: Event) {
    const id = (event as CustomEvent<string>).detail;
    const action = isDrawingNote && textActions.includes(id) ? undefined : commandPaletteActions[id];
    if (action && $selectedNote) {
      action();
    }
  }

  function handleEditorKeydown(event: KeyboardEvent) {
    // Only handle shortcuts when a note is selected
    if (!$selectedNote) return;

    const shortcuts = $settings.keyboardShortcuts;
    if (!shortcuts) return;

    // Undo and redo: inside the editor CodeMirror has already done it, and
    // doing it again here would undo twice.
    if (matchesShortcut(event, shortcuts.undo)) {
      if (event.defaultPrevented) return;
      event.preventDefault();
      handleUndo();
      return;
    }

    if (matchesShortcut(event, shortcuts.redo)) {
      if (event.defaultPrevented) return;
      event.preventDefault();
      handleRedo();
      return;
    }

    // Version History
    if (matchesShortcut(event, shortcuts.versionHistory)) {
      event.preventDefault();
      handleShowVersionHistory();
      return;
    }

    // Note Info
    if (matchesShortcut(event, shortcuts.noteInfo)) {
      event.preventDefault();
      handleShowInfo();
      return;
    }

    // Toggle Word Wrap
    if (matchesShortcut(event, shortcuts.toggleWordWrap) && !isDrawingNote) {
      event.preventDefault();
      handleWordWrapToggle();
      return;
    }

    // Toggle Preview
    if (matchesShortcut(event, shortcuts.togglePreview) && canPreview) {
      event.preventDefault();
      handlePreviewToggle();
      return;
    }

    // Duplicate Note
    if (matchesShortcut(event, shortcuts.duplicateNote)) {
      event.preventDefault();
      handleDuplicate();
      return;
    }

    // Export Note
    if (matchesShortcut(event, shortcuts.exportNote) && !isDrawingNote) {
      event.preventDefault();
      handleExport();
      return;
    }
  }

  let themeObserver: MutationObserver | null = null;

  /**
   * Save what is on a canvas and then the text, before a lock or a reload, or while the page
   * is hidden. Rejects if the drawing couldn't be saved, which the canvas has said by then.
   */
  async function saveEverything(): Promise<void> {
    const drawings = [drawingModal?.saveNow(), drawingNote?.saveNow()];
    try {
      for (const { status, ...result } of await Promise.allSettled(drawings)) {
        if (status === 'rejected' && 'reason' in result) throw result.reason;
      }
    } finally {
      await handleSave();
    }
  }

  function saveBeforeLeaving() {
    saveEverything().catch(() => {});
  }

  function handlePageHidden() {
    if (document.visibilityState === 'hidden') {
      saveBeforeLeaving();
    }
  }

  let stopFlushing: (() => void) | undefined;

  onMount(() => {
    stopFlushing = registerPendingSave(saveEverything, handleSave);
    window.addEventListener('pagehide', saveBeforeLeaving);
    document.addEventListener('visibilitychange', handlePageHidden);
    window.addEventListener('keydown', handleEditorKeydown);
    window.addEventListener('command-palette-action', handleCommandPaletteAction);

    // Set up theme observer to watch for dark mode changes
    const updateTheme = () => {
      const darkMode = document.documentElement.classList.contains('dark');
      isDarkMode = darkMode;
      currentTheme = darkMode ? 'dark' : 'light';
    };

    // Initial check
    updateTheme();

    // Watch for theme changes
    themeObserver = new MutationObserver(updateTheme);
    themeObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['class'],
    });

    // Fetch initial sync status
    syncService.getSyncStatus().then(status => {
      syncEnabled = status.isEnabled;
    });
  });

  onDestroy(() => {
    // After a lock everything is saved. When only the layout changes, it may not be.
    if (session?.hasUnsaved || openDrawing || drawingNote?.hasUnsaved()) {
      leaveNote();
    }
    isDestroyed = true;
    cancelAutosave();

    stopFlushing?.();
    window.removeEventListener('pagehide', saveBeforeLeaving);
    document.removeEventListener('visibilitychange', handlePageHidden);
    window.removeEventListener('keydown', handleEditorKeydown);
    window.removeEventListener('command-palette-action', handleCommandPaletteAction);

    // Disconnect theme observer
    if (themeObserver) {
      themeObserver.disconnect();
      themeObserver = null;
    }

    // Clean up all blob URLs
    revokeBlobUrls();
  });

  // Process attachment URLs in preview mode
  async function resolvePreviewAttachments() {
    const previewContainer = document.querySelector('[data-preview-container]');
    if (!previewContainer) return false;

    await resolveAttachmentPreviews({
      container: previewContainer,
      attachments,
      blobUrls,
      onPreviewAttachment: handlePreviewAttachment,
      onEditDrawing: isReadOnly ? undefined : handleEditDrawing,
      getErrorMessage: () => $_('editor.errors.loadingAttachment'),
    });
    return true;
  }

  // A drawing's file may come after its note, which it doesn't change
  $: if (showPreview && attachments.some(({ data }) => $arrivedAttachments.has(data))) {
    resolvePreviewAttachments();
  }

  afterUpdate(async () => {
    if (!showPreview) return;

    // This can run before EditorContent has put the new HTML on the page
    await tick();

    // Try to resolve immediately; if container isn't ready, retry on next frame
    const resolved = await resolvePreviewAttachments();
    if (!resolved) {
      requestAnimationFrame(() => resolvePreviewAttachments());
    }
  });
</script>

{#if isEditing && ($selectedNote || $isDraftMode)}
  <div
    class="h-full flex flex-col bg-white dark:bg-gray-900"
    use:dropzone={{ onDrop: handleFileUpload, onDragStateChange: handleDragStateChange, disabled: isReadOnly }}
    role="region"
    aria-label={$_('editor.noteEditor')}
  >
    <!-- Toolbar -->
    <div class="contents" inert={$coveredBy !== null}>
    <EditorToolbar
      pinned={$selectedNote?.pinned || false}
      archived={$selectedNote?.archived || false}
      locked={$selectedNote?.locked || false}
      readOnly={isReadOnly}
      {language}
      {showPreview}
      {canPreview}
      attachmentCount={listedAttachments.length}
      {forceMobileLayout}
      isDraftMode={$isDraftMode}
      {wordWrap}
      color={$selectedNote?.color}
      {availableLanguages}
      {editorMode}
      onEditorModeChange={handleEditorModeChange}
      onPin={handleTogglePin}
      onArchive={handleArchive}
      onLock={handleLock}
      onInsertDrawing={language === 'markdown' && $selectedNote ? handleInsertDrawing : undefined}
      onLanguageChange={handleLanguageChange}
      onTogglePreview={handlePreviewToggle}
      onShowAttachments={handleShowAttachments}
      onUndo={handleUndo}
      onRedo={handleRedo}
      onWordWrapToggle={handleWordWrapToggle}
      onSetColor={handleSetColor}
      onCopy={handleCopy}
      onCopyLink={handleCopyLink}
      onExport={handleExport}
      onPrintPdf={handlePrintPdf}
      onDuplicate={handleDuplicate}
      onShowInfo={handleShowInfo}
      onShowVersionHistory={handleShowVersionHistory}
      onDelete={requestDelete}
      onClose={handleClose}
      {copyNoteShortcut}
      {noteInfoShortcut}
      {versionHistoryShortcut}
    />
    </div>

    <!-- Tags Input + Content Editor/Preview -->
    <EditorContent
      bind:this={editorContent}
      noteId={$selectedNote?.id}
      {showPreview}
      {canPreview}
      bind:content
      bind:tags
      {language}
      {wordWrap}
      isDark={isDarkMode}
      {availableTags}
      {editorMode}
      readOnly={isReadOnly}
      {readOnlyBanner}
      {hasConflict}
      drawingHooks={pageHooks}
      onDrawingLost={onPageLost}
      bind:drawingNote
      onBack={handleClose}
      {forceMobileLayout}
      onResolveConflict={handleResolveConflict}
      bind:codeEditor
      onContentChange={() => handleInput()}
      onTagsChange={() => handleInput()}
      onTagClick={handleTagClick}
      onNoteLinkClick={handleNoteLinkClick}
      onImagePaste={handleImagePaste}
      onEditDrawing={isReadOnly ? undefined : handleEditDrawing}
      {previewHtml}
      {useIframePreview}
      rawContent={content}
      {attachments}
    />

    <div class="contents" inert={$coveredBy !== null}>
    <!-- Attachments Section - Only show if attachments exist or dragging files (hidden on mobile) -->
    {#if !forceMobileLayout && (listedAttachments.length > 0 || isDraggingFile)}
      <AttachmentsPanel
        readOnly={isReadOnly}
        attachments={listedAttachments}
        isExpanded={isAttachmentsExpanded}
        {isDraggingFile}
        {isUploading}
        backgroundColor={noteBackgroundColor ? hexWithOpacity(noteBackgroundColor, 0.15) : undefined}
        onToggleExpanded={toggleAttachments}
        onDelete={requestDeleteAttachment}
        onFileUpload={handleFileUpload}
      />
    {/if}

    <!-- Metadata Footer -->
    {#if $selectedNote}
      <EditorFooter
        version={$selectedNote.version}
        {modifiedAtFormatted}
        backgroundColor={noteBackgroundColor ? hexWithOpacity(noteBackgroundColor, 0.3) : undefined}
        isSynced={$selectedNote.syncedAt != null && $selectedNote.syncedAt >= $selectedNote.modifiedAt}
        {syncEnabled}
        neverSynced={$selectedNote.syncedAt == null}
        onShowVersionHistory={handleShowVersionHistory}
      />
    {/if}
    </div>
  </div>
{:else}
  <div class="h-full flex items-center justify-center text-gray-500 dark:text-gray-400">
    <div class="text-center">
      <p class="text-lg mb-2">{$_('editor.noNoteSelected')}</p>
      <p class="text-sm">{$_('editor.noNoteSelectedHint')}</p>
    </div>
  </div>
{/if}

<!-- Info Modal -->
{#if showInfoModal && $selectedNote}
  <NoteInfoModal
    show={showInfoModal}
    {noteStats}
    {language}
    noteId={$selectedNote.id}
    noteVersion={$selectedNote.version}
    {createdAtFormatted}
    {modifiedAtFormatted}
    onClose={() => showInfoModal = false}
    onShowVersionHistory={handleShowVersionHistory}
  />
{/if}

<!-- Version History Modal -->
<VersionHistoryModal
  show={showVersionHistory}
  readOnly={isReadOnly}
  noteId={$selectedNote?.id}
  currentVersion={$selectedNote?.version}
  onClose={() => showVersionHistory = false}
  onRestored={async (restoredId) => {
    // Reload the note to get decrypted content for display
    const updatedNote = await noteService.getNote(restoredId);
    if (!updatedNote) return;

    // Another note may have been opened while attachments were being fetched
    if (session?.noteId === restoredId) {
      cancelAutosave();
      showPreview = updatedNote.showPreview ?? false;
      session.replaceWith(updatedNote);
    }

    // Update note in store and search index
    updateNoteInStoreAndSearch(updatedNote);
  }}
/>

<!-- Drawing Canvas -->
{#if openDrawing}
  {@const open = openDrawing}
  <InkCanvasModal
    bind:this={drawingModal}
    drawing={open.drawing}
    onSave={drawing => saveDrawing(open, drawing)}
    isNew={open.isNew}
    failure={open.failure}
    onClose={closeDrawing}
    {forceMobileLayout}
  />
{/if}

<!-- Attachment Preview Modal -->
<AttachmentPreviewModal
  show={previewAttachment !== null}
  attachment={previewAttachment}
  onClose={closeAttachmentPreview}
  onDownload={handleDownloadAttachment}
/>

<!-- Attachments Modal (Mobile) -->
<MobileAttachmentsModal
  readOnly={isReadOnly}
  show={showAttachmentsModal}
  {forceMobileLayout}
  attachments={listedAttachments}
  {isUploading}
  onClose={() => showAttachmentsModal = false}
  onDelete={requestDeleteAttachment}
  onFileUpload={handleFileUpload}
/>

<!-- Attachment delete confirmation. After the attachments modal, so it sits on top. -->
<ConfirmModal
  show={attachmentToDelete !== null}
  title={$_('attachments.confirmDelete.title')}
  message={$_('attachments.confirmDelete.message')}
  confirmText={$_('attachments.confirmDelete.confirmButton')}
  cancelText={$_('common.cancel')}
  onConfirm={confirmDeleteAttachment}
  onCancel={() => attachmentToDelete = null}
/>

<!-- Color Picker Modal -->
<ColorPickerModal
  show={showColorPicker}
  currentColor={$selectedNote?.color}
  onColorSelect={handleColorSelected}
  onClose={() => showColorPicker = false}
/>

<!-- Delete Confirmation Modal -->
<ConfirmModal
  show={showDeleteConfirm}
  title={$_('editor.confirmDelete.title')}
  message={$_('editor.confirmDelete.message') + (deleteLosesPage ? `\n\n${$_('drawingNote.unsavedLost')}` : '')}
  confirmText={$_('common.delete')}
  cancelText={$_('common.cancel')}
  confirmClass="bg-red-600 hover:bg-red-700"
  onConfirm={handleDelete}
  onCancel={() => showDeleteConfirm = false}
/>

<!-- Conflict Resolution Modal -->
<ConflictResolutionModal
  show={showConflictModal}
  noteId={$selectedNote?.id}
  onClose={() => showConflictModal = false}
  onResolved={handleConflictResolved}
/>
