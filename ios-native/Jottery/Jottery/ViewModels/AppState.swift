import CryptoKit
import Foundation
import GRDB
import Network
import SwiftUI

/// Root application state — drives the entire UI.
@MainActor @Observable
final class AppState {

    // MARK: - Lock State

    var isFirstLaunch: Bool = true
    var isLocked: Bool = true {
        didSet { reportWhatWaited() }
    }
    /// A lock has begun, and waits for work that is being saved (see `startLock()`).
    private(set) var isLocking = false

    // MARK: - Notes

    var notes: [DecryptedNote] = [] {
        didSet { rebuildAllTags() }
    }
    var archivedNotes: [DecryptedNote] = [] {
        didSet { rebuildAllTags() }
    }
    var showArchive: Bool = false
    var selectedNoteId: String?
    var searchQuery: String = ""
    var sortOrder: SortOrder = .recent

    // MARK: - Sync

    var isSyncing: Bool = false
    var lastSyncAt: Date?
    var syncError: String?
    var syncEnabled: Bool = false
    var syncStatusMessage: String?

    /// What the synced account needs from the person.
    @ObservationIgnored private(set) lazy var account = SyncedAccount(app: self)

    /// Set when a Face ID unlock finds that the account has no wrapped key on
    /// the server. `MainView` then asks for the notes password once, so the key
    /// can be published (see `checkAccountKeyAfterBiometricUnlock()`).
    var needsNotesPasswordForAccountKey = false

    /// Set when a legacy vault finds that the account holds a different key.
    /// `MainView` then asks whether to move the vault onto it, because that
    /// re-encrypts everything and uploads it (see `mergeOntoAccountKey(_:)`).
    var pendingAccountKeyMerge: PendingAccountKeyMerge?

    /// Something about the account's key the user needs to know, shown by
    /// `MainView`. Nothing here stops the app working.
    var accountKeyNotice: AccountKeyNotice?

    /// Notes in use that the server listed as permanently deleted, when there
    /// are enough of them to be suspicious. They're in the bin, and `MainView`
    /// offers to put them back (see `restoreNotesRemovedByServer()`).
    var notesRemovedByServer: [String] = []
    /// Offer to turn on Face ID. Set here, not in the unlock screen, because a
    /// successful unlock replaces that screen before an alert on it could show.
    var offersFaceID = false

    /// Set while the whole vault is being re-encrypted, which can take a while.
    /// `ContentView` covers the app, and nothing may be encrypted until it's
    /// done: under the old key it would be unreadable once the switch is made.
    var isReKeying = false

    /// The attachments replaced this session, new id by old, by note. For an
    /// open editor, whose text can still name an old one
    /// (see `replacedAttachments(ofNote:)`).
    private var replacedAttachmentIds: [String: [String: String]] = [:]

    // MARK: - Drawing

    /// The drawing on the canvas. Held here and presented by `MainView`, not by the
    /// editor it was opened from: a sync can take that note away, or a wide screen
    /// turn narrow, and what is drawn mustn't go with the editor.
    var openDrawing: DrawingSession?
    /// Attachments named as drawings that turned out to be ordinary pictures.
    var notDrawings: Set<String> = []
    /// Drawings that turned out to be too new or too detailed to edit, by attachment.
    var closedDrawings: [String: DrawingPages.Page.Status] = [:]
    /// By note (see `drawingPages(ofNote:)`).
    @ObservationIgnored var drawingPages: [String: DrawingPages] = [:]
    /// Pictures of whole pages, larger than those of the attachment list.
    @ObservationIgnored var pageThumbnails = AttachmentThumbnails(maxPixels: 640, countLimit: 60)
    /// The same of old versions, by `AttachmentRef.data`: a version can have another file
    /// under an id than its note has.
    @ObservationIgnored let versionThumbnails = AttachmentThumbnails(maxPixels: 640, countLimit: 60)
    @ObservationIgnored let lastDrawing = LastDrawing()
    /// What a note held just before a drawing was put in its text, by note. If an open
    /// editor still shows that, it has nothing the note lacks.
    @ObservationIgnored var textBeforeDrawing: [String: NoteEditorFields] = [:]
    /// What has to be saved before a lock, or before the app is suspended.
    @ObservationIgnored var pendingSaves = PendingSaves()
    /// Replaced by tests.
    @ObservationIgnored var holdBackgroundTime: @MainActor () -> @MainActor () -> Void = BackgroundTime.hold
    @ObservationIgnored private(set) var lockInProgress: Task<Void, Never>?
    @ObservationIgnored private var isInBackground = false
    /// Messages for when the user can see them (see `reportWhenSeen(_:)`).
    @ObservationIgnored private var unseenMessages: [String] = []

    // MARK: - User-Facing Errors

    /// A transient, localised error message surfaced to the user via a
    /// toast (see `ToastView`), e.g. "Couldn't delete note." Set by
    /// `reportError(_:duration:)`, which also schedules it to auto-clear.
    var userErrorMessage: String?

    /// How a message waits out its `duration`. Tests replace this, to decide
    /// when a timer fires rather than race it.
    @ObservationIgnored var waitOutErrorMessage: @Sendable (Duration) async -> Void = { duration in
        try? await Task.sleep(for: duration)
    }

    #if DEBUG
    /// Demo screenshot mode: presents the settings sheet (see DemoSeedService).
    var demoShowSettings = false
    #endif

    // MARK: - Quick Actions

    var pendingQuickAction: String?
    var searchFocused: Bool = false

    // MARK: - Note List

    /// Never stored, and cleared at lock (see `RecentSearches`).
    var recentSearches = RecentSearches()
    /// How many notes match the search in the view that isn't showing, counted
    /// when the one that is showing has none.
    var matchesInOtherView = 0
    /// Opened from the toolbar or a keyboard command, and presented by `MainView`.
    var presentedSheet: AppSheet?
    /// Goes up when something needs the list on screen, as it may not be: see
    /// `focusSearch()`.
    var listRevealRequests = 0
    /// Whether the list is choosing notes for a bulk action. The bar's new note waits.
    var isSelectingNotes = false
    /// What's ticked in select mode. Held here with the mode, not by the list
    /// view, which is rebuilt when a wide screen turns narrow or back.
    var selectedNoteIds: Set<String> = []

    func endSelectingNotes() {
        isSelectingNotes = false
        selectedNoteIds.removeAll()
    }

    // MARK: - Lifecycle

    var backgroundedAt: ContinuousClock.Instant?

    // MARK: - Colours

    /// Category names and tag colours, decrypted. Empty while locked.
    var noteColours = NoteColourSettings()

    // MARK: - Backup Reminders

    /// Replaced in tests, which mustn't reach the real notification centre.
    @ObservationIgnored var backupReminders: any BackupReminderCentre = SystemBackupReminderCentre()

    // MARK: - Editor Font

    /// Multiplier applied to the system body font size.
    /// Persisted in UserDefaults so it survives app restarts.
    var editorFontScale: Double = {
        let saved = UserDefaults.standard.double(forKey: "editorFontScale")
        return saved > 0 ? saved : 1.0
    }() {
        didSet { UserDefaults.standard.set(editorFontScale, forKey: "editorFontScale") }
    }

    /// Effective font size in points (system body size * scale).
    var editorFontSize: CGFloat {
        let base = UIFont.preferredFont(forTextStyle: .body).pointSize
        return max(9, base * editorFontScale)
    }

    // MARK: - Settings

    var settings: UserSettings = .defaults

    // MARK: - Internal

    private(set) var db: DatabaseManager?
    private(set) var keyManager = KeyManager()
    var syncClient: SyncClient?
    var syncService: SyncService?

    /// Current unsaved editor state — NoteEditorView keeps this updated so
    /// `lock()` can flush pending changes before wiping the encryption key.
    @ObservationIgnored var pendingEditorNote: DecryptedNote?
    /// What the editor had loaded when that was typed, which the list can be ahead of.
    @ObservationIgnored var pendingEditorBase: NoteEditorFields?
    /// Edits that couldn't be saved as the app locked, or after a conflict resolution
    /// that failed, oldest first. Not in `pendingEditorNote`, which the editor takes for
    /// whatever is typed next. Saved with it at the next lock or unlock.
    @ObservationIgnored var waitingEdits: [WaitingEdit] = []
    /// The last edit that went into a new note, as its own had been deleted. Until the editor
    /// has heard of that, it can hand it over again, with more.
    @ObservationIgnored var editInNewNote: (edit: NoteEditorFields, id: String, newFileIds: [String: String])?
    /// Notes that an import or a restore on this device left in the bin, locked or archived.
    @ObservationIgnored var replacedHere: Set<String> = []
    /// Swept at launch, lock and wipe, so nothing decrypted outlives the session.
    @ObservationIgnored var temporaryFiles = TemporaryFiles.shared
    @ObservationIgnored var attachmentThumbnails = AttachmentThumbnails.shared
    @ObservationIgnored private var networkMonitor: NWPathMonitor?
    @ObservationIgnored private var networkWasSatisfied = true
    @ObservationIgnored private var autoSyncTask: Task<Void, Never>?
    /// Waits out the delay before a scheduled sync. Only replaced by tests.
    @ObservationIgnored var autoSyncPause: @Sendable (Duration) async -> Void = { try? await Task.sleep(for: $0) }
    /// Retries in a row after failures worth retrying (see `SyncRetry`).
    @ObservationIgnored private var syncRetryAttempts = 0
    @ObservationIgnored private var userErrorClearTask: Task<Void, Never>?

    /// Re-entrancy guard for `unlock(password:)` — checked-and-set at entry,
    /// cleared on every exit (including throw) via `defer`. Two concurrent
    /// unlock attempts (e.g. a biometric prompt racing a manual password
    /// entry) must have exactly one real effect (jottery-t94v).
    @ObservationIgnored private var isUnlocking = false

    /// Monotonically increasing ticket source shared by every refresh
    /// operation — both full reloads (`loadNotes()`) and incremental applies
    /// (`applySyncChanges(_:)`). Each refresh draws its own ticket from this
    /// counter at the very start, on the main actor, before any `await` —
    /// so ticket order always matches start order, regardless of which kind
    /// of refresh it is (jottery-t94v).
    @ObservationIgnored private var loadTicketCounter = 0

    /// The ticket of the most recently *published* refresh. A refresh may
    /// only publish if its ticket is newer than this — see
    /// `publishIfNewest(ticket:_:)`. Using `>` rather than `==` (the old
    /// epoch scheme) means a full reload and an incremental refresh that
    /// started around the same time are compared by start order instead of
    /// by kind: whichever started later wins, whether it's the full reload
    /// or the incremental. The old epoch scheme only bumped on full
    /// reloads, so a full reload that started *before* a concurrent
    /// incremental could still publish *after* it and clobber the
    /// incremental's fresher rows with its own older snapshot.
    @ObservationIgnored private var lastPublishedTicket = 0

    /// A dropped publication can lose data: the refresh that beat it may not
    /// have covered every id the dropped one touched. A dropped *full*
    /// reload obviously needs a retry (its own ids may be stale again). A
    /// dropped *incremental* also needs one — the refresh that beat it only
    /// covers all ids for certain if that refresh was itself a full reload;
    /// if it was a later-starting incremental, it may not have touched the
    /// ids the dropped one did. So any dropped publication, full or
    /// incremental, schedules exactly one follow-up full reload. This flag
    /// stops multiple drops in quick succession from each queuing their own
    /// retry (jottery-t94v).
    @ObservationIgnored private var isRetryReloadPending = false

    /// Draws the next ticket for a refresh operation. Must be called on the
    /// main actor before any `await` in the caller, so it captures start
    /// order.
    func nextLoadTicket() -> Int {
        loadTicketCounter += 1
        return loadTicketCounter
    }

    // Repositories (lazily initialised after DB is ready)
    private(set) var noteRepo: NoteRepository?
    private(set) var encryptionRepo: EncryptionRepository?
    private(set) var settingsRepo: SettingsRepository?
    private(set) var syncRepo: SyncRepository?
    @ObservationIgnored private var filenameCleanup: Task<Void, Never>?
    /// False from launch until the database has been tried, so that nothing decides
    /// which screen to show from the defaults.
    private(set) var isDatabaseReady = false
    @ObservationIgnored private var isOpeningDatabase = false
    /// Replaced by tests, to hold the database open partway.
    @ObservationIgnored var openDatabase: @Sendable () throws -> DatabaseManager = { try DatabaseManager() }
    /// Replaced by tests, to do something while an attachment was encrypting.
    @ObservationIgnored var attachmentWasSealed: () -> Void = {}
    /// Where the Face ID offer's answer is kept. Replaced by tests.
    @ObservationIgnored var defaults: UserDefaults = .standard
    /// Replaced by tests, which share the simulator's keychain.
    @ObservationIgnored var forgetEarlierInstall: () -> Void = KeychainService.deleteAll
    private(set) var versionRepo: VersionRepository?
    private(set) var attachmentRepo: AttachmentRepository?
    private(set) var savedSearchRepo: SavedSearchRepository?

    // MARK: - Saved Searches

    var savedSearches: [SavedSearchRepository.SavedSearch] = []

    // MARK: - Conflicts

    var pendingConflicts: [ConflictInfo] = []

    // MARK: - Inbox

    var inboxItems: [InboxItem] = []
    var inboxCount: Int { inboxItems.count }

    // MARK: - Search (background-threaded, debounced)

    /// Filtered + sorted notes, updated asynchronously to avoid blocking the main thread.
    var filteredNotes: [DecryptedNote] = []
    @ObservationIgnored private var searchTask: Task<Void, Never>?

    /// Notes displayed in the list — either active or archived depending on mode.
    var displayedNotes: [DecryptedNote] {
        showArchive ? archivedNotes : notes
    }

    var noteCount: Int { displayedNotes.count }
    var filteredCount: Int { filteredNotes.count }

    /// Call whenever `searchQuery`, `notes`, `archivedNotes`, `showArchive`,
    /// or `sortOrder` changes to recompute `filteredNotes` off the main thread.
    /// Debounces by 150 ms when a search query is active; immediate otherwise.
    func scheduleSearch() {
        searchTask?.cancel()
        let query = searchQuery
        let order = sortOrder

        // No debounce needed when query is empty — just sort (cheap).
        guard !query.trimmingCharacters(in: .whitespaces).isEmpty else {
            filteredNotes = SearchService.sort(notes: displayedNotes, order: order)
            matchesInOtherView = 0
            return
        }

        // Both lists, because `archived` reaches whichever one isn't showing.
        let source = notes + archivedNotes
        let archiveMode = showArchive
        let colours = noteColours

        searchTask = Task {
            // Debounce while typing
            try? await Task.sleep(for: .milliseconds(150))
            guard !Task.isCancelled else { return }

            // Run expensive filter + sort off the main thread
            let (results, elsewhere) = await Task.detached(priority: .userInitiated) {
                let filtered = SearchService.filter(notes: source, query: query, archiveMode: archiveMode, colours: colours)
                let elsewhere = filtered.isEmpty
                    ? SearchService.filter(notes: source, query: query, archiveMode: !archiveMode, colours: colours).count
                    : 0
                return (SearchService.sort(notes: filtered, order: order), elsewhere)
            }.value

            guard !Task.isCancelled else { return }
            self.filteredNotes = results
            self.matchesInOtherView = elsewhere
        }
    }

    /// Pre-warm formatters and the keyboard subsystem so the first
    /// search-bar tap doesn't stall. Runs after the UI has transitioned.
    func scheduleSearchWarmUp() {
        Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(200))
            Date.warmUpForSearch()
        }
    }

    /// All unique tags across all notes, sorted alphabetically.
    ///
    /// Memoised (jottery-fxmq): `TagInputView` reads this on every keystroke,
    /// and it used to `flatMap` both note arrays on every access — O(notes)
    /// per character typed. Rebuilding is now driven by `didSet` on
    /// `notes`/`archivedNotes` instead: those are the only two properties
    /// `allTags` derives from, and Swift fires `didSet` for *every* mutation
    /// of a stored array property — full reassignment (`notes = active`),
    /// `insert`/`removeAll`, and in-place element writes (`notes[i] = x`)
    /// alike. That means every current and future publication site (loadNotes,
    /// applySyncChanges, saveNote, createNote, delete/archive/restore/
    /// unarchive, importSharedInboxItems) invalidates `allTags` for free,
    /// without each one needing its own call to a rebuild function — the
    /// fewest-touch-points option versus threading an explicit
    /// `rebuildAllTags()` call (or invalidation-flag set) through every one
    /// of those call sites individually. A plain read is then an O(1)
    /// stored-property access, so per-keystroke cost is back to a lookup,
    /// not a rebuild.
    private(set) var allTags: [String] = []

    private func rebuildAllTags() {
        let tagSets = notes.flatMap(\.tags) + archivedNotes.flatMap(\.tags)
        allTags = Array(Set(tagSets)).sorted()
    }

    // MARK: - Initialisation

    /// Open the database, off the main thread. iOS kills an app that takes over 10
    /// seconds to start, and opening can take that long: a migration, or a checkpoint
    /// of a large write-ahead log, scales with the vault. Killed partway, the same
    /// work starts again at the next launch, so it can stop the app opening for good.
    func initialise() async {
        guard db == nil, !isOpeningDatabase else { return }
        isOpeningDatabase = true
        defer { isOpeningDatabase = false }

        removeTemporaryFiles()

        let open = openDatabase
        do {
            let database = try await withCheckedThrowingContinuation { continuation in
                DispatchQueue.global(qos: .userInitiated).async {
                    continuation.resume(with: Result { try open() })
                }
            }
            try initialise(database: database, forgetEarlierInstall: forgetEarlierInstall)
            clearOldFilenamesInBackground()
        } catch {
            // Database init failed — stay on first launch screen
            isFirstLaunch = true
            isDatabaseReady = true
        }
    }

    /// Wait for the database, opening it if nobody has yet. `wipeAllData` reopens
    /// it in the background, so anything that wipes and then needs it waits here.
    /// False if it wouldn't open, or hasn't after `attempts` looks (about ten
    /// seconds' worth).
    func waitForDatabase(attempts: Int = 400) async -> Bool {
        await initialise()
        var left = attempts
        while !isDatabaseReady, left > 0 {
            left -= 1
            try? await Task.sleep(for: .milliseconds(25))
        }
        return db != nil
    }

    /// Blank the plaintext filenames older builds stored, a few rows at a time. Each
    /// row's attachment data gets rewritten with it, so this keeps out of the way of
    /// everything else, and picks up at the next launch if it doesn't finish.
    private func clearOldFilenamesInBackground() {
        guard let attachmentRepo else { return }
        filenameCleanup = Task.detached(priority: .background) {
            while !Task.isCancelled, (try? attachmentRepo.clearOldFilenames(limit: 5)) ?? 0 > 0 {
                try? await Task.sleep(for: .milliseconds(100))
            }
        }
    }

    /// Remove every file that held something on its way in or out of the vault,
    /// and the pictures of attachments kept in memory.
    private func removeTemporaryFiles() {
        temporaryFiles.removeAll()
        TemporaryFiles.removeLeftovers()
        attachmentThumbnails.removeAll()
        pageThumbnails.removeAll()
        versionThumbnails.removeAll()
        lastDrawing.clear()
    }

    /// Wire repositories to a specific database. Internal so tests can
    /// inject a temporary database instead of the app-support default.
    ///
    /// `forgetEarlierInstall` runs when the database opened and holds no vault:
    /// an earlier install's Keychain items are all that could be left, and they
    /// include its master key and API key. A database that can't be opened, as
    /// on a locked device, throws before that, and says nothing about the vault.
    func initialise(database: DatabaseManager, forgetEarlierInstall: () -> Void = {}) throws {
        // Wire auto-lock so the timer triggers a full app lock (UI + key wipe)
        keyManager.onAutoLock = { [weak self] in
            self?.startLock()
        }

        VaultFromBackup.removeLeftovers(besides: database)

        self.db = database
        let verRepo = VersionRepository(db: database)
        self.versionRepo = verRepo
        self.noteRepo = NoteRepository(db: database, versionRepo: verRepo)
        self.encryptionRepo = EncryptionRepository(db: database)
        self.settingsRepo = SettingsRepository(db: database)
        self.syncRepo = SyncRepository(db: database)
        self.attachmentRepo = AttachmentRepository(db: database)
        self.savedSearchRepo = SavedSearchRepository(db: database)

        // Check if vault exists
        let hasVault = try encryptionRepo?.isVaultSetUp() ?? false
        isFirstLaunch = !hasVault
        isDatabaseReady = true
        if !hasVault { forgetEarlierInstall() }

        // Load settings
        if let loaded = try settingsRepo?.get() {
            settings = loaded
            sortOrder = loaded.sort
            keyManager.autoLockTimeout = TimeInterval(loaded.autoLockTimeout * 60)
        }
    }

    // MARK: - Vault Setup

    /// Create a new vault with the given password.
    /// When importing from another device, pass the existing `salt` and `iterations`
    /// so the same password derives the same encryption key.
    ///
    /// Key derivation (PBKDF2, ~600k iterations) and the dependent
    /// wrap/verification-token encrypt run inside `Task.detached`, mirroring
    /// `unlock(password:)` — only plain `Data`/`String` values cross back to
    /// the MainActor, where `keyManager` (MainActor-bound) is updated and the
    /// resulting metadata is persisted.
    func createVault(password: String, existingSalt: Data? = nil, existingIterations: UInt32? = nil) async throws {
        guard let encryptionRepo else { throw AppStateError.notInitialised }

        if let salt = existingSalt {
            // Legacy import path — use provided salt/iterations for compatibility
            let iterations = existingIterations ?? CryptoService.defaultIterations

            let (keyData, verificationJSON) = try await Task.detached(priority: .userInitiated) {
                let key = try CryptoService.deriveKey(password: password, salt: salt, iterations: iterations)

                let verificationEncrypted = try CryptoService.encryptText(
                    EncryptionMetadata.verificationPlaintext, key: key
                )
                let verificationJSON = try CryptoService.serializeEncryptedJSON(verificationEncrypted)

                let keyData = key.withUnsafeBytes { Data($0) }
                return (keyData, verificationJSON)
            }.value

            let metadata = EncryptionMetadata.new(
                salt: salt, iterations: iterations, verification: verificationJSON
            )
            try encryptionRepo.store(metadata)

            keyManager.unlockWithKeyData(keyData)
        } else {
            // New vault — use envelope encryption from the start
            let masterKeyData = CryptoService.generateMasterKey()

            // Generate device salt; the expensive device-key derivation plus
            // the dependent wrap/verification-encrypt steps run off-main.
            let deviceSalt = CryptoService.generateSalt()

            let (localBlob, verificationJSON) = try await Task.detached(priority: .userInitiated) {
                let deviceKey = try CryptoService.deriveKey(
                    password: password,
                    salt: deviceSalt,
                    iterations: CryptoService.defaultIterations
                )

                // Wrap master key locally
                let localWrapped = try CryptoService.wrapMasterKey(masterKeyData, with: deviceKey)
                let localBlob = try CryptoService.serializeEncryptedJSON(localWrapped)

                // Create verification token encrypted with the master key
                let masterKey = SymmetricKey(data: masterKeyData)
                let verificationEncrypted = try CryptoService.encryptText(
                    EncryptionMetadata.verificationPlaintext, key: masterKey
                )
                let verificationJSON = try CryptoService.serializeEncryptedJSON(verificationEncrypted)

                return (localBlob, verificationJSON)
            }.value

            // One write: a vault stopped partway through would read as a legacy
            // vault whose token never matches, and refuse every password.
            try encryptionRepo.store(EncryptionMetadata.newEnvelope(
                deviceSalt: deviceSalt, localWrappedMaster: localBlob, verification: verificationJSON
            ))

            keyManager.unlockWithKeyData(masterKeyData)
        }

        isFirstLaunch = false
        isLocked = false

        // Load notes (should be empty for new vault)
        try await loadNotes()
    }

    // MARK: - Unlock

    /// Attempt to unlock with the given password.
    /// Returns true if successful.
    ///
    /// Ordering (preserved from PR #98): derive → verify → set key (on the
    /// MainActor) → flush pending editor note → `loadNotes()` → `isLocked = false`.
    /// Key derivation (PBKDF2, ~600k iterations) and the verification-token
    /// decrypt are the expensive steps, so both run inside `Task.detached` —
    /// `keyManager` is MainActor-bound and is only touched after the detached
    /// work hands back plain `Data`.
    @discardableResult
    func unlock(password: String) async throws -> Bool {
        // Re-entrancy guard: the check-and-set below runs synchronously (no
        // `await` yet), so on MainActor exactly one concurrent caller wins —
        // the other returns false immediately rather than racing a second
        // derive/verify/loadNotes cycle against the first (jottery-t94v).
        guard !isUnlocking else {
            Log.debug("[Unlock] already in progress — ignoring re-entrant call")
            return false
        }
        isUnlocking = true
        defer { isUnlocking = false }

        guard let encryptionRepo else { throw AppStateError.notInitialised }

        guard let metadata = try encryptionRepo.get() else {
            throw AppStateError.noVault
        }

        #if DEBUG
        let unlockStart = CFAbsoluteTimeGetCurrent()
        #endif

        var masterKeyData: Data

        if metadata.envelopeVersion != nil {
            // Envelope unlock path — derive device key, unwrap master key, and
            // verify, all off the main thread; only the resulting key bytes
            // cross back to the MainActor.
            guard let deviceSaltB64 = metadata.deviceSalt,
                  let deviceSalt = Data(base64Encoded: deviceSaltB64),
                  let wrappedJSON = metadata.localWrappedMaster else {
                throw AppStateError.invalidSalt
            }
            let verificationJSON = metadata.verification

            do {
                masterKeyData = try await Task.detached(priority: .userInitiated) {
                    #if DEBUG
                    let deriveStart = CFAbsoluteTimeGetCurrent()
                    #endif
                    let deviceKey = try CryptoService.deriveKey(
                        password: password,
                        salt: deviceSalt,
                        iterations: CryptoService.defaultIterations
                    )
                    #if DEBUG
                    Log.debug(String(format: "[Unlock] derive: %.1fms", (CFAbsoluteTimeGetCurrent() - deriveStart) * 1000))
                    let verifyStart = CFAbsoluteTimeGetCurrent()
                    #endif

                    let wrapped = try CryptoService.parseEncryptedJSON(wrappedJSON)
                    let unwrapped: Data
                    do {
                        unwrapped = try CryptoService.unwrapMasterKey(wrapped, with: deviceKey)
                    } catch {
                        throw AppStateError.wrongPassword
                    }

                    if let verificationJSON {
                        let candidateKey = SymmetricKey(data: unwrapped)
                        guard AppState.verifyWithToken(verificationJSON, key: candidateKey) else {
                            throw AppStateError.wrongPassword
                        }
                    }
                    #if DEBUG
                    Log.debug(String(format: "[Unlock] verify: %.1fms", (CFAbsoluteTimeGetCurrent() - verifyStart) * 1000))
                    #endif

                    return unwrapped
                }.value
            } catch {
                if let appError = error as? AppStateError, case .wrongPassword = appError {
                    keyManager.lock()
                    isLocked = true
                }
                throw error
            }

            keyManager.unlockWithKeyData(masterKeyData)
        } else {
            // Legacy unlock path — derive key directly from password + salt,
            // then verify, both off the main thread.
            guard let saltData = metadata.saltData else {
                throw AppStateError.invalidSalt
            }
            guard let iterations = metadata.iterationCount else { throw AppStateError.invalidSalt }
            let verificationJSON = metadata.verification
            let db = self.db

            do {
                masterKeyData = try await Task.detached(priority: .userInitiated) {
                    #if DEBUG
                    let deriveStart = CFAbsoluteTimeGetCurrent()
                    #endif
                    let key = try CryptoService.deriveKey(password: password, salt: saltData, iterations: iterations)
                    #if DEBUG
                    Log.debug(String(format: "[Unlock] derive: %.1fms", (CFAbsoluteTimeGetCurrent() - deriveStart) * 1000))
                    let verifyStart = CFAbsoluteTimeGetCurrent()
                    #endif

                    let verified: Bool
                    if let verificationJSON {
                        verified = AppState.verifyWithToken(verificationJSON, key: key)
                    } else {
                        verified = AppState.verifyByDecryptingNote(key: key, db: db)
                    }
                    #if DEBUG
                    Log.debug(String(format: "[Unlock] verify: %.1fms", (CFAbsoluteTimeGetCurrent() - verifyStart) * 1000))
                    #endif

                    guard verified else {
                        throw AppStateError.wrongPassword
                    }

                    return key.withUnsafeBytes { Data($0) }
                }.value
            } catch {
                keyManager.lock()
                isLocked = true
                throw error
            }

            keyManager.unlockWithKeyData(masterKeyData)
        }

        let key = SymmetricKey(data: masterKeyData)
        masterKeyData.wipe()

        if biometricKeyNeedsRefresh {
            biometricKeyNeedsRefresh = false
            if keyManager.isBiometricEnabled {
                try? keyManager.enableBiometricUnlock()
            }
        }

        // Retry any edit that failed to flush at lock time now that the key
        // is available again.
        flushPendingEditorNote()
        await repairStoredData()

        #if DEBUG
        let loadStart = CFAbsoluteTimeGetCurrent()
        #endif
        try await loadNotes()
        #if DEBUG
        Log.debug(String(format: "[Unlock] loadNotes: %.1fms", (CFAbsoluteTimeGetCurrent() - loadStart) * 1000))
        Log.debug(String(format: "[Unlock] total: %.1fms", (CFAbsoluteTimeGetCurrent() - unlockStart) * 1000))
        #endif
        isLocked = false

        // Auto-purge deleted notes older than 30 days
        let purged = (try? noteRepo?.purgeOldDeletedNotes(key: key)) ?? 0
        if purged > 0 {
            Log.debug("[Purge] Removed \(purged) deleted note(s) older than 30 days")
        }

        Log.debug("[Sync] unlock: calling setupSync()")
        setupSync()
        scheduleSearchWarmUp()
        importSharedInboxItems()

        // Upgrade old vaults: store a verification token if missing
        if metadata.verification == nil {
            try? upgradeVaultVerification(key: key)
        }

        // Background envelope setup (non-fatal). Legacy vaults are migrated;
        // envelope vaults have the server key published if it is missing, which
        // repairs accounts whose first device never uploaded one.
        seeToAccount(password: password) { app in
            _ = await EnvelopeService.tryEnvelopeSetup(
                appState: app,
                password: password,
                masterKey: key,
                vault: metadata
            )
        }

        return true
    }

    /// After an unlock, by Face ID if there's no `password`: find out what the account needs, before the first sync of a
    /// device that hasn't joined a sealed one. Then `keepKey`, which is version 1's upkeep of the account's key, unless
    /// that has nothing to do with the account any more.
    func seeToAccount(password: String?, _ keepKey: @escaping @MainActor (AppState) async -> Void) {
        guard settings.syncEnabled else { return }
        account.begin { [weak self] in
            guard let self, await !account.followUp(password: password), !isLocked else { return }
            Task { await keepKey(self) }
        }
    }

    /// Everything that a joining or a move can have stored. An open editor keeps its text, and takes the rest from the list.
    func readAgain() async {
        do { try await loadNotes() } catch { Log.debug("[Sync] could not read the vault again: \(error)") }
        if let syncService { await showWaitingConflicts(of: syncService) }
    }

    /// Clean up what older builds left in the vault. Runs on every unlock, and
    /// before sync starts, so the first push carries the repairs.
    func repairStoredData() async {
        guard let noteRepo, let key = keyManager.masterKey else { return }
        await Task.detached(priority: .userInitiated) {
            do {
                let repaired = try noteRepo.encryptPlaintextAttachmentFilenames(key: key)
                if repaired > 0 {
                    Log.debug("[Repair] Encrypted attachment filenames in \(repaired) note(s)")
                }
            } catch {
                Log.debug("[Repair] Couldn't encrypt attachment filenames: \(error)")
            }
        }.value
    }

    /// Whether the key now loaded is this vault's key, checked against the
    /// vault's verification token. Face ID keeps its own copy of the master
    /// key; if the vault moved to a new key and that copy was not refreshed
    /// (the app killed in between), Face ID would load the old key: the vault
    /// would look empty and new notes would be saved under the wrong key.
    /// Vaults too old to have a token cannot be checked, and pass.
    func loadedKeyMatchesVault() -> Bool {
        guard let key = keyManager.masterKey else { return false }
        guard let token = (try? encryptionRepo?.get())?.verification else { return true }
        return AppState.verifyWithToken(token, key: key)
    }

    /// Set when Face ID loaded an out-of-date key. The next password unlock
    /// then stores the current key for Face ID.
    @ObservationIgnored var biometricKeyNeedsRefresh = false

    /// Verify a candidate vault (notes) password against the currently
    /// stored vault metadata, without any side effects — no key is loaded
    /// into `keyManager`, `isLocked` is untouched, `loadNotes()` isn't
    /// called. Mirrors the derive → verify half of `unlock(password:)` for
    /// both the envelope and legacy metadata shapes.
    ///
    /// Used before wrapping the envelope master key with a password (e.g.
    /// `SyncSetupView`'s "Notes password" field) — getting that wrong
    /// silently uploads a key wrapped with the wrong secret, which every
    /// other device fails to onboard from (jottery-md6b). Key derivation
    /// (PBKDF2, ~600k iterations) runs off the main thread via
    /// `Task.detached`, matching `unlock(password:)`.
    func verifyVaultPassword(_ password: String) async -> Bool {
        guard let encryptionRepo, let metadata = try? encryptionRepo.get() else { return false }

        if metadata.envelopeVersion != nil {
            guard let deviceSaltB64 = metadata.deviceSalt,
                  let deviceSalt = Data(base64Encoded: deviceSaltB64),
                  let wrappedJSON = metadata.localWrappedMaster else {
                return false
            }
            let verificationJSON = metadata.verification

            return await Task.detached(priority: .userInitiated) {
                guard let deviceKey = try? CryptoService.deriveKey(
                    password: password,
                    salt: deviceSalt,
                    iterations: CryptoService.defaultIterations
                ) else { return false }
                guard let wrapped = try? CryptoService.parseEncryptedJSON(wrappedJSON),
                      let unwrapped = try? CryptoService.unwrapMasterKey(wrapped, with: deviceKey) else {
                    return false
                }
                guard let verificationJSON else { return true }
                let candidateKey = SymmetricKey(data: unwrapped)
                return AppState.verifyWithToken(verificationJSON, key: candidateKey)
            }.value
        } else {
            guard let saltData = metadata.saltData else { return false }
            guard let iterations = metadata.iterationCount else { return false }
            let verificationJSON = metadata.verification
            let db = self.db

            return await Task.detached(priority: .userInitiated) {
                guard let key = try? CryptoService.deriveKey(password: password, salt: saltData, iterations: iterations) else {
                    return false
                }
                if let verificationJSON {
                    return AppState.verifyWithToken(verificationJSON, key: key)
                }
                return AppState.verifyByDecryptingNote(key: key, db: db)
            }.value
        }
    }

    /// Verify the key by decrypting the stored verification token.
    /// `static` (and takes no `self`) so it can run inside `Task.detached`
    /// without capturing the MainActor-isolated `AppState` instance.
    nonisolated private static func verifyWithToken(_ json: String, key: SymmetricKey) -> Bool {
        EncryptionMetadata.isToken(json, of: key)
    }

    /// Verify the key by decrypting one note from the database.
    /// Returns true if decryption succeeds, or if there are no notes to test against.
    /// `static` with an explicit `db` parameter for the same reason as
    /// `verifyWithToken` above — safe to call from a detached task.
    nonisolated private static func verifyByDecryptingNote(key: SymmetricKey, db: DatabaseManager?) -> Bool {
        guard let db else { return false }
        do {
            let record = try db.dbPool.read { database in
                try NoteRecord.filter(Column("deleted") == false).limit(1).fetchOne(database)
            }
            guard let record else {
                // No notes — can't verify, but empty vault is safe to enter
                return true
            }
            let encContent = try CryptoService.parseEncryptedJSON(record.content)
            _ = try CryptoService.decryptText(encContent, key: key)
            return true
        } catch {
            return false
        }
    }

    /// Store a verification token on an old vault that doesn't have one.
    private func upgradeVaultVerification(key: SymmetricKey) throws {
        guard let encryptionRepo, var metadata = try encryptionRepo.get() else { return }
        let encrypted = try CryptoService.encryptText(
            EncryptionMetadata.verificationPlaintext, key: key
        )
        metadata.verification = try CryptoService.serializeEncryptedJSON(encrypted)
        try encryptionRepo.store(metadata)
    }

    /// Flush the in-flight editor state. Returns true when persisted (or
    /// when there was nothing pending).
    ///
    /// Kept in memory on failure — the plaintext of the user's own unsaved
    /// edit is a smaller risk than silently destroying it at lock time; the
    /// retry happens on the next successful unlock.
    @discardableResult
    internal func flushPendingEditorNote() -> Bool {
        // First, while it's known which notes have a newer edit staged.
        try? saveWaitingEdits()
        return flushStagedEdit() && waitingEdits.isEmpty
    }

    private func flushStagedEdit() -> Bool {
        guard let pending = pendingEditorNote else { return true }
        guard !isReKeying, let noteRepo, let key = keyManager.masterKey else { return false }
        do {
            // The pages of a drawing may have changed since the editor handed this over.
            let latest = pending.syntaxLanguage == NoteType.drawing ? try noteRepo.get(id: pending.id, key: key) : nil
            // The list may show a newer note by now than the editor had
            let shown = displayedNote(id: pending.id).flatMap { $0.modifiedAt == pending.modifiedAt ? $0 : nil }
            let base = pendingBase(ofNote: pending.id) ?? shown.map { NoteEditorFields(note: $0) }
            do {
                try noteRepo.update(
                    latest.map(NoteEditorFields(note: pending).applied) ?? pending, over: base.map { .fields($0) } ?? .another,
                    isTyped: true, key: key
                )
            } catch let error as AppStateError where error.meansNewNote {
                try saveEditInNewNote(NoteEditorFields(note: pending), over: base, held: pending)
            }
            pendingEditorNote = nil
            return true
        } catch {
            Log.debug("[Lock] failed to flush pending edit: \(error)")
            return false
        }
    }

    /// Lock once everything unsaved is saved, or the time for that is up: nothing
    /// may stop a lock.
    func requestLock() async {
        startLock()
        await lockInProgress?.value
    }

    /// The same for a caller that can't wait. With nothing to save, the app is locked
    /// when this returns.
    func startLock() {
        guard lockInProgress == nil else { return }
        guard !isLocked, !pendingSaves.isEmpty else {
            lock()
            return
        }
        isLocking = true
        let release = holdBackgroundTime()
        lockInProgress = Task {
            // A page iOS has suspended doesn't answer, whether or not there's anything to lose.
            let isDone = await pendingSaves.runAll(limit: Self.lastSaveLimit)
            if !isDone, openDrawing?.hasUnsaved == true { reportWhenSeen(L.inkLostOnLock) }
            if !isLocked { lock() }
            isLocking = false
            lockInProgress = nil
            release()
        }
    }

    /// Have unsaved work saved, as the app may soon be suspended, and not come back.
    private func saveBeforeSuspension() {
        guard !pendingSaves.isEmpty, !isLocking else { return }
        let release = holdBackgroundTime()
        Task {
            // What fails is still on the canvas, which says so.
            _ = await pendingSaves.runAll(limit: Self.backgroundSaveLimit)
            release()
        }
    }

    /// Tell the user what became of their work, now or as soon as they can see it: a
    /// message would be gone by the time they had unlocked or come back.
    func reportWhenSeen(_ message: String) {
        if !unseenMessages.contains(message) { unseenMessages.append(message) }
        reportWhatWaited()
    }

    private func reportWhatWaited() {
        guard !isLocked, !isLocking, !isInBackground, !unseenMessages.isEmpty else { return }
        reportError(unseenMessages.joined(separator: "\n"), duration: .seconds(6))
        unseenMessages = []
    }

    /// Lock the application, now. Whatever isn't saved by then is lost, so anything
    /// the user or a timer does goes through `requestLock()` or `startLock()`.
    func lock() {
        Log.debug("[Sync] lock: clearing syncService, syncEnabled=false")
        // What there is to say is for after the unlock
        let wasLocking = isLocking
        isLocking = true
        defer { isLocking = wasLocking }
        // Flush any pending editor save while the key is still available.
        // On failure the pending note is retained in memory and retried on
        // the next successful unlock (see flushPendingEditorNote).
        flushPendingEditorNote()
        if let unsaved = pendingEditorNote { holdForUnlock(unsaved, loaded: pendingBase(ofNote: unsaved.id)) }

        teardownSync()

        keyManager.lock()
        isLocked = true
        removeTemporaryFiles()
        resetSessionState()
    }

    /// Everything in memory that belongs to an unlocked session: decrypted
    /// notes, what was selected or open, and prompts raised while it ran. The
    /// one list for `lock()` and `wipeAllData()`, which each had their own and
    /// had drifted apart. A new property that holds anything from the vault, or
    /// that only means something while it is open, is cleared here.
    ///
    /// `syncError` is one: it can name attachments.
    ///
    /// Kept through a lock on purpose: `searchQuery` (still there on unlock), the
    /// settings and the repositories. So is `waitingEdits`, the only note text left in
    /// memory, and only if saving it before the lock failed: losing what the user typed
    /// would be worse, so it's tried again at the next unlock. A wipe clears all of these itself.
    private func resetSessionState() {
        // A refresh decrypting right now holds an older ticket, so it can't put
        // what it decrypted back in memory behind the lock screen.
        lastPublishedTicket = nextLoadTicket()
        searchTask?.cancel()
        notes = []
        archivedNotes = []
        filteredNotes = []
        savedSearches = []
        noteColours = NoteColourSettings()
        pendingConflicts = []
        syncError = nil
        syncStatusMessage = nil
        inboxItems = []
        notesRemovedByServer = []
        selectedNoteId = nil
        endSelectingNotes()
        recentSearches.clear()
        replacedAttachmentIds = [:]
        openDrawing?.close(savedAll: false)
        openDrawing = nil
        notDrawings = []
        closedDrawings = [:]
        drawingPages = [:]
        textBeforeDrawing = [:]
        editInNewNote = nil
        pendingEditorBase = nil
        presentedSheet = nil
        forgetAccountKeyQuestions()
        offersFaceID = false
    }

    /// Stop everything that talks to the server and let go of the sync objects,
    /// so a revoked key stops being used and the master key they hold is
    /// released. Used whenever sync ends: lock, disconnect, deleting the
    /// account, and wiping the vault.
    func teardownSync() {
        stopNetworkMonitor()
        autoSyncTask?.cancel()
        autoSyncTask = nil
        if let service = syncService {
            Task { await service.stop() }
        }
        syncClient = nil
        syncService = nil
        syncEnabled = false
        // Only that service could resolve them. The next one reads them again.
        pendingConflicts = []
    }

    /// Start afresh with an account this device has just been registered with.
    func beginSyncAccount(userId: String) throws {
        try syncRepo?.beginAccount(userId: userId)
        forgetAccountKeyQuestions()
        defaults.removeObject(forKey: Self.disconnectUnfinishedKey)
    }

    /// Set while the database still holds an account that this device has left.
    static let disconnectUnfinishedKey = "syncDisconnectUnfinished"

    /// End sync on this device: the credentials, the account and the setting
    /// go, and the sync objects are let go. Notes stay. Used after the device
    /// is unlinked and after the account is deleted; neither calls the server
    /// from here.
    func disconnectSyncLocally() {
        KeychainService.deleteAPIKey()
        KeychainService.deleteClientId()
        defaults.set(true, forKey: Self.disconnectUnfinishedKey)
        finishDisconnecting()
        forgetAccountKeyQuestions()
        teardownSync()
    }

    /// What there was to ask or tell about the key of an account that has been left.
    private func forgetAccountKeyQuestions() {
        needsNotesPasswordForAccountKey = false
        pendingAccountKeyMerge = nil
        accountKeyNotice = nil
        forgetSealedKeySending()
        account.forget()
    }

    /// Clear the account a device has left from the database, the key of a sealed
    /// one with it. If that fails, it's tried again at the next unlock.
    private func finishDisconnecting() {
        guard defaults.bool(forKey: Self.disconnectUnfinishedKey) else { return }
        settings.syncEnabled = false
        settings.syncEndpoint = nil
        guard let settingsRepo, let syncRepo else { return }
        var isFinished = true
        for clear in [syncRepo.clearAccount, { try settingsRepo.updateSync(enabled: false, endpoint: nil) }] {
            do {
                try clear()
            } catch {
                Log.debug("[Sync] The account this device left can't be cleared yet: \(error)")
                isFinished = false
            }
        }
        if isFinished { defaults.removeObject(forKey: Self.disconnectUnfinishedKey) }
    }

    // MARK: - Account Key (Face ID Unlock)

    enum AccountKeyPublishResult: Equatable {
        case published
        case wrongPassword
        case failed
    }

    /// After a Face ID unlock, check whether the account's wrapped key is
    /// missing from the server, and if so flag that the notes password is
    /// needed to publish it.
    ///
    /// A password unlock publishes a missing key during envelope setup, but
    /// Face ID has no password to wrap the key with. A device that only ever
    /// unlocked with Face ID therefore never published, and other devices could
    /// not connect (jottery-x40w). The check itself needs no password. Server
    /// or network errors are ignored: the check runs again on the next unlock.
    func checkAccountKeyAfterBiometricUnlock() async {
        guard settings.syncEnabled,
              let syncClient, let syncRepo,
              let userId = (try? syncRepo.getMetadata())?.userId,
              !userId.isEmpty, (try? syncRepo.isJoined()) == false else {
            return
        }
        let connection = syncRepo.db.syncTurns.connection
        do {
            let serverKey = try await syncClient.getWrappedKey()
            // The user may have locked again while the request was in flight, or left the account.
            if serverKey == nil && !isLocked && syncRepo.isStill(connection) {
                Log.debug("[Envelope] Face ID unlock: server has no wrapped key — asking for the notes password")
                needsNotesPasswordForAccountKey = true
            }
        } catch {
            Log.debug("[Envelope] Face ID unlock: wrapped key check failed (will retry next unlock): \(error)")
        }
    }

    /// Publish the account key with the notes password the user has just
    /// entered in response to `needsNotesPasswordForAccountKey`. Runs the same
    /// envelope setup as a password unlock, so an existing server key is never
    /// overwritten.
    ///
    /// Connecting a device publishes its key with this too, with a client of its own: the password was typed
    /// before the server was asked, so it's checked again.
    func publishMissingAccountKey(password: String, syncClient: SyncClient? = nil) async -> AccountKeyPublishResult {
        // As read before the password is checked, so that a change during that is noticed
        guard let vault = try? encryptionRepo?.get() else { return .failed }
        guard await verifyVaultPassword(password) else { return .wrongPassword }
        guard let masterKey = keyManager.masterKey else { return .failed }
        let ok = await EnvelopeService.tryEnvelopeSetup(
            appState: self,
            password: password,
            masterKey: masterKey,
            syncClient: syncClient,
            vault: vault
        )
        guard ok else { return .failed }
        needsNotesPasswordForAccountKey = false
        return .published
    }

    /// The user agreed to move this vault onto the account's key.
    func mergeOntoAccountKey(_ pending: PendingAccountKeyMerge) async {
        pendingAccountKeyMerge = nil
        do {
            // The server has it wrapped with the password that opened it
            try await switchVaultToMasterKey(
                pending.accountKey, notesPassword: pending.notesPassword, isNewToServer: pending.hasNewPassword
            )
        } catch {
            Log.debug("[Envelope] Merging onto the account key failed: \(error)")
            reportError(L.syncMergeFailedOnUnlock)
        }
    }

    /// What became of the wrapped key of the last password change, on a device that has joined a sealed
    /// account. Nil if it still waits. After `passwordChangedElsewhere`, the user has to hear that new
    /// devices need the password of the other one. `SyncRepository.keyMark` says so for as long as it's true.
    private(set) var sealedKeySending: SealedVaultService.KeySending?
    /// Counts them, as the answer to one can come after the next has begun, or after the account was left.
    @ObservationIgnored private var sealedKeySendings = 0

    private func forgetSealedKeySending() {
        sealedKeySending = nil
        sealedKeySendings += 1
    }

    /// The last of these, for tests to wait for.
    @ObservationIgnored private(set) var keySending: Task<Void, Never>?

    /// The account's key under a new notes password, to be stored with that. Nil if no server has one.
    private func accountKey(_ masterKey: Data, under newPassword: String) async throws -> WaitingAccountKey? {
        guard settings.syncEnabled, let syncRepo else { return nil }
        return try await EnvelopeService.waitingKey(syncRepo: syncRepo, newPassword: newPassword, masterKeyData: masterKey)
    }

    /// After a password change, which has stored `waiting`. If this fails, it's retried at the next unlock or
    /// sync, so the user only needs telling.
    private func send(_ waiting: WaitingAccountKey) {
        guard let syncRepo else { return }
        keySending = Task { [syncClient] in
            let isSent = await EnvelopeService.sendWaitingKey(
                syncRepo: syncRepo, syncClient: syncClient, over: waiting.connection
            )
            if !isSent { reportError(L.changePasswordServerKeyPending, duration: .seconds(8)) }
        }
    }

    // MARK: - User-Facing Errors

    /// Publish a localised, user-facing error message (e.g. "Couldn't
    /// delete note") and schedule it to auto-clear after `duration`.
    /// Overwriting with a newer message cancels any earlier clear-timer, so
    /// a slow-to-fire old timer can never wipe out a message that replaced
    /// it (mirrors the `syncStatusMessage` auto-clear pattern used by
    /// `triggerSync()`/`forceFullSync()`). `duration` defaults to 4s but is
    /// overridable — tests pass a short duration instead of a fake clock.
    func reportError(_ message: String, duration: Duration = .seconds(4)) {
        userErrorMessage = message
        userErrorClearTask?.cancel()
        userErrorClearTask = Task { @MainActor [weak self, waitOutErrorMessage] in
            await waitOutErrorMessage(duration)
            guard !Task.isCancelled else { return }
            if self?.userErrorMessage == message {
                self?.userErrorMessage = nil
            }
        }
    }

    // MARK: - Notes CRUD

    func loadNotes() async throws {
        guard let noteRepo, let key = keyManager.masterKey else { return }
        loadNoteColours(key: key)
        // Draw a ticket before the detached decrypt starts — on the main
        // actor, before any await — so it reflects this call's start order
        // relative to any other in-flight refresh (jottery-t94v).
        let ticket = nextLoadTicket()
        let savedSearchRepo = self.savedSearchRepo
        // Decrypting the whole vault is O(notes) — never on the main thread (jottery-bzar).
        let (active, archived, searches) = try await Task.detached(priority: .userInitiated) {
            (try noteRepo.listActive(key: key),
             try noteRepo.listArchived(key: key),
             (try? savedSearchRepo?.listAll(key: key)) ?? [])
        }.value

        let published = publishIfNewest(ticket: ticket) {
            notes = active
            archivedNotes = archived
            savedSearches = searches
        }
        guard published else {
            Log.debug("[Sync] loadNotes: superseded by a newer refresh (ticket \(ticket) <= \(lastPublishedTicket)) — discarding")
            await retryFullReloadIfNeeded()
            return
        }
        Log.debug("[Sync] loadNotes: decrypted \(active.count + archived.count) record(s) — full reload")
        scheduleSearch()
    }

    /// Test seam for the publish-ordering guard (jottery-t94v): runs
    /// `publish` only if `ticket` is newer than the last published ticket,
    /// i.e. no other refresh that started later has published since the
    /// caller drew `ticket` before its detached work. `loadNotes()` and
    /// `applySyncChanges(_:)` both funnel their publication through this
    /// single choke point, and both draw tickets from the same counter, so
    /// this compares start order across full reloads and incremental
    /// applies alike rather than favouring one kind over the other.
    /// Exercised directly in tests — deterministic — rather than by racing
    /// real `Task`s against `loadNotes()`, which is inherently
    /// timing-dependent and flaky.
    @discardableResult
    func publishIfNewest(ticket: Int, _ publish: () -> Void) -> Bool {
        guard ticket > lastPublishedTicket else { return false }
        publish()
        lastPublishedTicket = ticket
        // A sync can have deleted the note that is typed in, or locked or archived it. In the same turn,
        // as the editor goes next, or takes no more
        if let staged = pendingEditorNote, displayedNote(id: staged.id).map({ $0.locked || $0.archived }) ?? true {
            saveEditorEdit(NoteEditorFields(note: staged))
        }
        return true
    }

    /// Runs after any dropped publication (full or incremental) to guarantee
    /// convergence — see the `isRetryReloadPending` doc comment for why both
    /// kinds need this, not just full reloads. Coalesces concurrent drops
    /// into a single follow-up `loadNotes()`.
    private func retryFullReloadIfNeeded() async {
        guard !isRetryReloadPending else {
            // This retry was dropped too, or is about to be. One more covers it.
            retryWasDropped = true
            return
        }
        isRetryReloadPending = true
        defer { isRetryReloadPending = false }
        for _ in 0..<Self.maxRetryReloads {
            retryWasDropped = false
            try? await loadNotes()
            guard retryWasDropped else { return }
        }
    }

    /// Something has to end this, and the next sync catches whatever it missed.
    private static let maxRetryReloads = 3
    @ObservationIgnored private var retryWasDropped = false

    /// Apply a change this device just made to the lists. A refresh already
    /// running read the database before that change, so it mustn't publish over
    /// it: drawing a ticket drops it, and its retry reads the change back.
    func changeLists(_ change: () -> Void) {
        lastPublishedTicket = nextLoadTicket()
        change()
        // The list as shown follows, whether or not the list view is on screen to
        // ask for it: beside a note it can be hidden, and previous and next go by it.
        scheduleSearch()
    }

    /// Change a note wherever it's held: it's in one list or the other.
    private func changeNoteInLists(id: String, _ change: (inout DecryptedNote) -> Void) {
        changeLists {
            if let index = notes.firstIndex(where: { $0.id == id }) {
                change(&notes[index])
            }
            if let index = archivedNotes.firstIndex(where: { $0.id == id }) {
                change(&archivedNotes[index])
            }
        }
    }

    /// Above this many changed ids, an incremental refresh isn't worth it —
    /// treat the change set as ambiguous/oversized and fall back to a full
    /// reload instead of decrypting them one by one.
    private static let maxIncrementalChangeCount = 100

    /// Refresh only the notes a sync cycle touched (`SyncChanges`) instead of
    /// decrypting and republishing the whole vault via `loadNotes()`. Falls
    /// back to a full reload when: the caller marks the change set ambiguous
    /// (`fullReloadRequired`), it's larger than `maxIncrementalChangeCount`
    /// ids, or a decrypt for one of the changed ids fails outright — a stale
    /// row is worse than one extra full reload, so any doubt goes to
    /// `loadNotes()`, which is always correct.
    func applySyncChanges(_ changes: SyncChanges) async {
        let totalIds = changes.updatedIds.count + changes.deletedIds.count
        guard !changes.fullReloadRequired, totalIds <= Self.maxIncrementalChangeCount else {
            try? await loadNotes()
            return
        }
        guard totalIds > 0 else { return }
        guard let noteRepo, let key = keyManager.masterKey else { return }

        // Draw a ticket before the detached decrypt starts — on the main
        // actor, before any await — exactly like loadNotes(). Both kinds of
        // refresh share the same counter, so whichever started later wins
        // the publish race, regardless of kind (jottery-t94v).
        let ticket = nextLoadTicket()

        let ids = changes.updatedIds
        // Decrypt just the changed records off the main thread, batched into
        // one detached task — mirrors loadNotes()'s off-main decrypt (jottery-bzar).
        let refreshed: [DecryptedNote]? = await Task.detached(priority: .userInitiated) {
            var result: [DecryptedNote] = []
            result.reserveCapacity(ids.count)
            for id in ids {
                guard let note = try? noteRepo.get(id: id, key: key) else { return nil }
                result.append(note)
            }
            return result
        }.value

        guard let refreshed else {
            // A decrypt failure for a changed id — don't risk leaving a
            // stale row, fall back to a full reload.
            try? await loadNotes()
            return
        }

        let deletedIds = changes.deletedIds
        let applied = publishIfNewest(ticket: ticket) {
            for note in refreshed {
                notes.removeAll { $0.id == note.id }
                archivedNotes.removeAll { $0.id == note.id }
                // Soft-deleted (or hard-deleted-but-still-listed) notes belong in
                // neither list — matches loadNotes()'s listActive/listArchived filters.
                guard !note.deleted else { continue }
                if note.archived {
                    archivedNotes.insert(note, at: 0)
                } else {
                    notes.insert(note, at: 0)
                }
            }

            for id in deletedIds {
                notes.removeAll { $0.id == id }
                archivedNotes.removeAll { $0.id == id }
            }
        }

        guard applied else {
            Log.debug("[Sync] applySyncChanges: superseded by a newer refresh (ticket \(ticket) <= \(lastPublishedTicket)) — discarding, retrying with a full reload")
            await retryFullReloadIfNeeded()
            return
        }

        Log.debug("[Sync] applySyncChanges: refreshed \(refreshed.count) record(s), removed \(changes.deletedIds.count) — incremental")
        scheduleSearch()
    }

    /// Resolve a note id for the detail pane, whichever list it lives in.
    /// Archived notes are absent from `notes` (archiveNote removes them), so a
    /// lookup limited to `notes` made archived rows unopenable (jottery-1rqp).
    func displayedNote(id: String) -> DecryptedNote? {
        notes.first(where: { $0.id == id }) ?? archivedNotes.first(where: { $0.id == id })
    }

    /// Ids and titles for the note links in `content`. Only a note that looks
    /// like it has links pays for this, or hands the titles to a web view.
    /// Titles are whole, so a `[[wiki link]]` to a long title still resolves; a
    /// note with none goes by the placeholder, which a link by id shows.
    func noteTitles(linkedFrom content: String) -> [String: String] {
        guard content.contains("[[") || content.contains("(link:") || content.contains("(note:") else { return [:] }
        return Dictionary((notes + archivedNotes).map { note in
            let title = note.linkTitle
            return (note.id, title.isEmpty ? L.noteUntitled : title)
        }, uniquingKeysWith: { first, _ in first })
    }

    /// Follow a note link, wherever the note is. It may have been deleted.
    func openLinkedNote(id: String) {
        if displayedNote(id: id) != nil {
            selectedNoteId = id
        } else {
            reportError(L.previewNoteNotFound)
        }
    }

    func createNote(
        content: String = "", tags: [String] = [], syntaxLanguage: String? = nil
    ) throws -> DecryptedNote? {
        guard !isReKeying else { throw AppStateError.vaultBusy }
        guard let noteRepo, let key = keyManager.masterKey else { return nil }
        let note = try noteRepo.create(
            content: content,
            tags: tags,
            // Text that came from somewhere else isn't a calculation because
            // new notes are, so this is only for a blank note.
            syntaxLanguage: syntaxLanguage ?? (content.isEmpty ? defaultNoteType : nil),
            key: key
        )
        changeLists { notes.insert(note, at: 0) }
        selectedNoteId = note.id
        scheduleAutoSync()
        return note
    }

    /// `base` is what it was changed from, if that isn't what the list shows. `isTyped` as for
    /// `NoteRepository.update`.
    func saveNote(_ note: DecryptedNote, over base: NoteEditorFields? = nil, isTyped: Bool = false) throws {
        guard !isReKeying else { throw AppStateError.vaultBusy }
        guard let noteRepo, let key = keyManager.masterKey else { throw AppStateError.notInitialised }
        let seen = base ?? displayedNote(id: note.id).map { NoteEditorFields(note: $0) }
        try noteRepo.update(note, over: seen.map { .fields($0) }, isTyped: isTyped, key: key)

        // Update in-memory
        var updated = note
        updated.modifiedAt = Date()
        changeNoteInLists(id: note.id) { $0 = updated }
        // The note list renders filteredNotes — recompute so title/preview/tags
        // update immediately, and push the change to the server once edits settle.
        scheduleSearch()
        scheduleAutoSync()
    }

    /// Save what the editor holds onto the note as it stands now, so a pin, a lock
    /// or new attachments that landed since the editor loaded it aren't undone. `loaded` is
    /// what the editor had then. The list can show something newer by now.
    func saveEditorFields(_ fields: NoteEditorFields, loaded: NoteEditorFields? = nil) throws {
        // While locked, no note is on show, which doesn't mean that it's gone.
        guard keyManager.masterKey != nil else { throw AppStateError.notInitialised }
        guard let latest = displayedNote(id: fields.noteId) else { throw AppStateError.noteNotFound }
        // A drawing's pages aren't the editor's: see `applied`
        let base = loaded.map { NoteEditorFields(note: $0.applied(to: latest)) }
        guard let base, base != NoteEditorFields(note: latest) else {
            return try saveNote(fields.applied(to: latest), isTyped: true)
        }
        try saveNote(fields.applied(to: latest), over: base, isTyped: true)
        // It can have more than was saved to it now
        refreshNoteFromStore(id: fields.noteId)
    }

    private func pendingBase(ofNote id: String) -> NoteEditorFields? {
        pendingEditorNote?.id == id && pendingEditorBase?.noteId == id ? pendingEditorBase : nil
    }

    /// Save what the editor holds, for the editor's own saves, which have no
    /// one to throw to. If the note has gone, or can't be edited any more, it goes into a new one. If it can't
    /// be saved, the edit stays staged and is retried at the next lock or unlock,
    /// and the user is told. Returns whether it was saved.
    @discardableResult
    func saveEditorEdit(_ fields: NoteEditorFields, loaded: NoteEditorFields? = nil) -> Bool {
        let base = loaded ?? pendingBase(ofNote: fields.noteId)
        do {
            do {
                try saveEditorFields(fields, loaded: base)
            } catch let error as AppStateError where error.meansNewNote {
                try saveEditInNewNote(fields, over: base)
            }
            if pendingEditorNote?.id == fields.noteId { pendingEditorNote = nil }
            return true
        } catch {
            Log.debug("[Editor] save failed: \(error)")
            let staged = pendingEditorNote.flatMap { $0.id == fields.noteId ? $0 : nil }
            // Once it has locked, nothing is on show
            let held = isLocked ? waitingEdits.last { $0.note.id == fields.noteId }?.note : nil
            let edited = fields.applied(to: displayedNote(id: fields.noteId) ?? staged ?? held ?? unlistedNote(fields))
            if isLocked { holdForUnlock(edited, loaded: base) } else { (pendingEditorNote, pendingEditorBase) = (edited, base) }
            reportError(L.errorCouldntSaveNote)
            return false
        }
    }

    /// The note of an edit that no list has any more. It's as the edit found it: not in the bin.
    private func unlistedNote(_ edit: NoteEditorFields) -> DecryptedNote {
        if let noteRepo, let key = keyManager.masterKey, var note = try? noteRepo.get(id: edit.noteId, key: key) {
            (note.deleted, note.deletedAt) = (false, nil)
            return note
        }
        let now = Date()
        return DecryptedNote(
            id: edit.noteId, createdAt: now, modifiedAt: now, content: edit.content, tags: edit.tags, attachments: [],
            pinned: false, archived: false, locked: false, deleted: false, version: 0, wordWrap: edit.wordWrap,
            syntaxLanguage: edit.syntaxLanguage, showPreview: edit.showPreview, color: edit.color, hashChain: [],
            needsSync: true, decryptedAt: now
        )
    }

    /// Have an edit that a lock couldn't save wait for the unlock, apart from what is
    /// typed after that. The editor hands over the same text more than once.
    private func holdForUnlock(_ edit: DecryptedNote, loaded: NoteEditorFields?) {
        if pendingEditorNote?.id == edit.id { pendingEditorNote = nil }
        // From after the lock, it was typed after the last one, to the same note
        let earlier = isLocked ? waitingEdits.last { $0.note.id == edit.id } : nil
        if let earlier, earlier.note.content.hasSameBytes(as: edit.content),
           NoteEditorFields(note: earlier.note) == NoteEditorFields(note: edit) { return }
        let base = earlier == nil ? try? noteRepo?.getRaw(id: edit.id) : earlier?.base
        waitingEdits.append(WaitingEdit(
            note: edit, baseHash: earlier == nil ? base?.contentHash : earlier?.baseHash, base: base,
            loaded: earlier == nil ? loaded : earlier?.loaded, heldAt: Date().iso8601
        ))
    }

    /// An edit that has had to wait: see `waitingEdits`.
    struct WaitingEdit {
        let id = UUID()
        let note: DecryptedNote
        /// The note's content hash when the edit was handed over. Another by the
        /// time it's saved means the note has newer text.
        let baseHash: String?
        /// The note at that time, as stored: one without a hash is known by its fields.
        var base: NoteRecord?
        /// What the editor had loaded when it was typed, if that's known. The stored note can be ahead of it.
        var loaded: NoteEditorFields?
        let heldAt: String
        /// A conflict on the note has been resolved since, or a newer edit to it saved, so
        /// it goes into history whatever the note's hash says.
        var historyOnly = false
    }

    /// Save the edits that are waiting, or only those to one note. Any that can't
    /// be saved go on waiting, and the first error is thrown at the end.
    private func saveWaitingEdits(toNote noteId: String? = nil) throws {
        var failure: Error?
        var failedNoteIds = Set<String>()
        // Newest first: it goes on the note, and an older one then into history. So
        // if it can't be saved, the older ones wait as well, or one would go on the
        // note in its place.
        for id in waitingEdits.reversed().map(\.id) {
            // As it is by now: saving a newer one marks it
            guard let waiting = waitingEdits.first(where: { $0.id == id }), noteId == nil || waiting.note.id == noteId,
                  !failedNoteIds.contains(waiting.note.id) else { continue }
            do {
                try save(waiting)
                waitingEdits.removeAll { $0.id == waiting.id }
                // The note needn't show it: the newest edit can have been to undo the older
                // ones, and then it changes nothing. They may have to wait for another time.
                for index in waitingEdits.indices where waitingEdits[index].note.id == waiting.note.id {
                    waitingEdits[index].historyOnly = true
                }
            } catch {
                Log.debug("[Editor] an edit is still waiting: \(error)")
                failure = failure ?? error
                failedNoteIds.insert(waiting.note.id)
            }
        }
        if let failure { throw failure }
    }

    /// If the note has been deleted, locked or archived since it was typed in, the text becomes a new one.
    private func save(_ waiting: WaitingEdit) throws {
        guard !isReKeying else { throw AppStateError.vaultBusy }
        guard let noteRepo, let key = keyManager.masterKey else { throw AppStateError.notInitialised }
        let edit = waiting.note
        let found = try noteRepo.saveWaitingEdit(
            NoteEditorFields(note: edit), baseHash: waiting.baseHash, base: waiting.base, heldAt: waiting.heldAt,
            historyOnly: waiting.historyOnly || pendingEditorNote?.id == edit.id, key: key
        )
        if found != .nowhere {
            refreshNoteFromStore(id: edit.id)
            // An older one that a newer edit has followed isn't missed
            if found == .inHistory, !waiting.historyOnly, pendingEditorNote?.id != edit.id, account.isJoined {
                reportWhenSeen(L.account(.lateHistory))
            }
            return
        }
        guard waiting.historyOnly else {
            let base = waiting.loaded
                ?? waiting.base.flatMap { try? noteRepo.decrypt($0, key: key) }.map { NoteEditorFields(note: $0) }
            return try saveEditInNewNote(NoteEditorFields(note: edit), over: base, held: edit)
        }
        // There's no history to go into any more, and the newer edit has a new note already
        let note = try noteRepo.create(
            content: edit.content, tags: edit.tags, syntaxLanguage: edit.syntaxLanguage, key: key
        )
        changeLists { notes.insert(note, at: 0) }
        scheduleSearch()
        scheduleAutoSync()
    }

    /// Put the note as stored into version history, before an edit overwrites it.
    func keepCurrentVersion(ofNote id: String) throws {
        guard let noteRepo, let versionRepo, let record = try noteRepo.getRaw(id: id) else { return }
        try versionRepo.createVersion(from: record, reason: "pre-overwrite", key: keyManager.masterKey)
    }

    /// Make a new note from this one: its type, colour and attachments too, or a
    /// calc note would come back as plain markdown. Attachments are copied under
    /// new ids, except one whose blob isn't here, which may still be on its way:
    /// both notes refer to that one. A pinned, locked or archived note's copy is
    /// none of those, as on the web.
    func duplicateNote(id: String) throws {
        guard !isReKeying else { throw AppStateError.vaultBusy }
        guard let noteRepo, let attachmentRepo, let key = keyManager.masterKey else { return }
        // What's in the editor counts, not what was last saved.
        flushPendingEditorNote()
        guard let original = try noteRepo.get(id: id, key: key) else { return }

        let duplicate = try Self.withCopiedFiles(of: original, in: attachmentRepo, key: key) { attachments, newIds in
            try noteRepo.create(
                content: NoteCombining.content(original.content, followingCopies: newIds),
                tags: original.tags, copying: original, attachments: attachments, key: key
            )
        }
        changeLists { notes.insert(duplicate, at: 0) }
        selectedNoteId = duplicate.id
        scheduleAutoSync()
    }

    /// Have a copy of the note made with its files, which go by a new id each. One that isn't here is
    /// shared. If the copy can't be made, nothing is left of the files.
    static func withCopiedFiles(
        of note: DecryptedNote, in repo: AttachmentRepository, key: SymmetricKey,
        make: (_ attachments: [AttachmentRef], _ newIds: [String: String]) throws -> DecryptedNote
    ) throws -> DecryptedNote {
        var copied: [String] = []
        do {
            let (attachments, newIds) = try copyFiles(of: note, in: repo, key: key) { copied.append($0) }
            return try make(attachments, newIds)
        } catch {
            for id in copied { try? repo.deleteBlob(id: id) }
            throw error
        }
    }

    private static func copyFiles(
        of note: DecryptedNote, in repo: AttachmentRepository, key: SymmetricKey, stored: (_ id: String) -> Void
    ) throws -> (attachments: [AttachmentRef], newIds: [String: String]) {
        var attachments: [AttachmentRef] = []
        var newIds: [String: String] = [:]
        for ref in note.attachments {
            guard let blob = try repo.getBlob(id: ref.data) else {
                var kept = ref
                kept.filename = try AttachmentFilename.encrypted(ref.filename, key: key)
                attachments.append(kept)
                continue
            }
            let newId = CryptoService.generateUUID()
            newIds[ref.id] = newId
            try repo.storeBlob(id: newId, mimeType: ref.mimeType, size: ref.size, data: blob)
            stored(newId)
            var copy = ref.copied(to: newId)
            copy.filename = try AttachmentFilename.encrypted(ref.filename, key: key)
            attachments.append(copy)
        }
        return (attachments, newIds)
    }

    func deleteNote(id: String) throws {
        guard let noteRepo, saveOpenEdits(toNotes: [id]) else { return }
        try noteRepo.softDelete(id: id, key: keyManager.masterKey)
        changeLists {
            notes.removeAll { $0.id == id }
            archivedNotes.removeAll { $0.id == id }
        }
        if selectedNoteId == id {
            selectedNoteId = nil
        }
        scheduleAutoSync()
    }

    /// Delete a note from the bin for good, on every device.
    func permanentlyDeleteNote(id: String) throws {
        guard let noteRepo else { return }
        try noteRepo.permanentlyDelete(id: id, key: keyManager.masterKey)
        scheduleAutoSync()
    }

    /// Put back what a sync moved to the bin (`notesRemovedByServer`). Pushing
    /// the notes again brings them back on the server too.
    func restoreNotesRemovedByServer() async {
        let ids = notesRemovedByServer
        notesRemovedByServer = []
        guard let noteRepo else { return }
        do {
            for id in ids { try noteRepo.restore(id: id, key: keyManager.masterKey) }
            try await loadNotes()
            scheduleAutoSync()
        } catch {
            reportError(L.errorCouldntRestoreNote)
        }
    }

    // MARK: - Many Notes at Once

    /// Move notes to the bin: one transaction and one reload, however many.
    func deleteNotes(ids: Set<String>) async throws {
        guard let noteRepo, saveOpenEdits(toNotes: ids) else { return }
        let key = keyManager.masterKey
        try await Task.detached(priority: .userInitiated) { try noteRepo.softDelete(ids: Array(ids), key: key) }.value
        if let selected = selectedNoteId, ids.contains(selected) { selectedNoteId = nil }
        try await loadNotes()
        scheduleAutoSync()
    }

    func archiveNotes(ids: Set<String>) async throws {
        guard let noteRepo, saveOpenEdits(toNotes: ids) else { return }
        let key = keyManager.masterKey
        try await Task.detached(priority: .userInitiated) { try noteRepo.archive(ids: Array(ids), key: key) }.value
        if let selected = selectedNoteId, ids.contains(selected) { selectedNoteId = nil }
        try await loadNotes()
        scheduleAutoSync()
    }

    /// Apply `change` to each of these notes, off the main thread, and reload
    /// once. `change` says whether it did anything. Returns how many failed.
    func updateNotes(
        ids: Set<String>,
        change: @escaping @Sendable (inout DecryptedNote) -> Bool
    ) async throws -> Int {
        guard !isReKeying else { throw AppStateError.vaultBusy }
        guard let noteRepo, let key = keyManager.masterKey else { return 0 }
        let selected = (notes + archivedNotes).filter { ids.contains($0.id) }
        let failures = await Task.detached(priority: .userInitiated) {
            var failures = 0
            for note in selected {
                do {
                    try noteRepo.update(note, key: key, change)
                } catch {
                    failures += 1
                }
            }
            return failures
        }.value
        try await loadNotes()
        scheduleAutoSync()
        return failures
    }

    func restoreNote(id: String) async throws {
        guard let noteRepo else { return }
        try noteRepo.restore(id: id, key: keyManager.masterKey)
        try await loadNotes()
        scheduleAutoSync()
    }

    func togglePin(id: String) throws {
        guard let noteRepo else { return }
        try noteRepo.togglePin(id: id, key: keyManager.masterKey)
        changeNoteInLists(id: id) { $0.pinned.toggle() }
        scheduleSearch()
        scheduleAutoSync()
    }

    func archiveNote(id: String) throws {
        guard let noteRepo, saveOpenEdits(toNotes: [id]) else { return }
        let archivedAt = try noteRepo.archive(id: id, key: keyManager.masterKey)
        if var note = notes.first(where: { $0.id == id }) {
            // Moved across, as the store now has it. Reloading the archive
            // would decrypt every note in it, on the main actor, to add one.
            note.archived = true
            note.archivedAt = archivedAt
            note.modifiedAt = archivedAt
            changeLists {
                notes.removeAll { $0.id == id }
                archivedNotes.removeAll { $0.id == id }
                archivedNotes.insert(note, at: 0)
            }
        } else {
            try loadArchivedNotes()
        }
        if selectedNoteId == id { selectedNoteId = nil }
        scheduleAutoSync()
    }

    func unarchiveNote(id: String) async throws {
        guard let noteRepo else { return }
        try noteRepo.unarchive(id: id, key: keyManager.masterKey)
        changeLists { archivedNotes.removeAll { $0.id == id } }
        if selectedNoteId == id { selectedNoteId = nil }
        try await loadNotes()
        scheduleAutoSync()
    }

    func toggleLock(id: String) throws {
        // First, or it would seem to have been typed into a note that was locked elsewhere
        guard let noteRepo, saveOpenEdits(toNotes: [id]) else { return }
        try noteRepo.toggleLock(id: id, key: keyManager.masterKey)
        changeNoteInLists(id: id) {
            $0.locked.toggle()
            $0.lockedAt = $0.locked ? Date() : nil
        }
        scheduleSearch()
        scheduleAutoSync()
    }

    func loadArchivedNotes() throws {
        guard let noteRepo, let key = keyManager.masterKey else { return }
        let archived = try noteRepo.listArchived(key: key)
        changeLists { archivedNotes = archived }
    }

    // MARK: - Saved Searches

    func saveSearch(name: String, query: String) throws {
        guard let savedSearchRepo, let key = keyManager.masterKey else { return }
        let search = try savedSearchRepo.create(name: name, query: query, key: key)
        savedSearches.append(search)
    }

    func deleteSavedSearch(id: String) throws {
        guard let savedSearchRepo else { return }
        try savedSearchRepo.delete(id: id, key: keyManager.masterKey)
        savedSearches.removeAll { $0.id == id }
    }

    func applySavedSearch(id: String) {
        guard let search = savedSearches.first(where: { $0.id == id }) else { return }
        searchQuery = search.query
    }

    // MARK: - Conflict Resolution

    /// `shown` is the conflict as the user has seen it.
    @discardableResult
    func resolveConflict(noteId: String, strategy: ConflictResolutionStrategy, shown: ConflictInfo? = nil) async throws -> Bool {
        // Asked before anything is saved: the list can outlast the service that
        // found the conflict, and then there's nothing to resolve.
        guard let service = syncService,
              await service.pendingConflicts.contains(where: { $0.id == noteId }) else {
            pendingConflicts.removeAll { $0.id == noteId }
            return false
        }
        // It locked, or sync ended, while that was being asked.
        guard syncService === service else { return false }

        // One left over from an earlier attempt is part of the local side too.
        do {
            try saveWaitingEdits(toNote: noteId)
        } catch {
            throw ConflictResolutionError.unsavedEdit
        }

        // The editor has closed by now, and saved. If that failed, its edit is only
        // staged: it has to be in the note that's kept, the copy or history, not
        // written over the outcome by the next lock.
        let unsavedEdit = editNoteCannotTake(id: noteId)
        if unsavedEdit == nil, !saveEditorEdits(toNotes: [noteId]) {
            throw ConflictResolutionError.unsavedEdit
        }
        // Not left staged meanwhile, or a lock before this returns would save it
        // over the outcome. It's saved after all if it wasn't kept.
        let handedOver = unsavedEdit == nil ? nil : pendingEditorNote
        let loaded = pendingBase(ofNote: noteId)
        let baseHash = handedOver == nil ? nil : (try? noteRepo?.getRaw(id: noteId))?.contentHash
        if handedOver != nil { pendingEditorNote = nil }
        let vault = db
        var resolved = false
        defer {
            // Unless the vault has been wiped.
            if !resolved, let handedOver, db === vault {
                waitingEdits.append(WaitingEdit(
                    note: handedOver, baseHash: baseHash, loaded: loaded, heldAt: Date().iso8601
                ))
                try? saveWaitingEdits(toNote: noteId)
            }
        }
        do {
            resolved = try await service.resolveConflict(
                noteId: noteId, strategy: strategy, unsavedEdit: unsavedEdit, shown: shown
            )
        } catch ConflictResolutionError.changed {
            await showWaitingConflicts(of: service)
            throw ConflictResolutionError.changed
        }
        let remaining = await service.pendingConflicts
        // Not after a lock, which has cleared them.
        if syncService === service { pendingConflicts = remaining }
        guard resolved else { return false }
        // One held meanwhile, by another attempt that failed, is from before this
        // choice. The hash needn't show it: Keep Mine leaves that as it was.
        for index in waitingEdits.indices where waitingEdits[index].note.id == noteId {
            waitingEdits[index].historyOnly = true
        }
        try? saveWaitingEdits(toNote: noteId)
        try? await loadNotes()
        // Sync immediately so keepLocal pushes the resolved note and keepBoth
        // pushes the duplicate — no manual refresh needed.
        await triggerSync()
        return true
    }

    // MARK: - Attachments

    func addAttachment(to noteId: String, url: URL, filename: String, mimeType: String) throws {
        try addAttachment(to: noteId, data: try Data(contentsOf: url), filename: filename, mimeType: mimeType)
    }

    /// The attachment as it was added, with its name in the clear, or nil if
    /// there's nothing to add it to.
    @discardableResult
    func addAttachment(
        to noteId: String,
        data fileData: Data,
        filename rawFilename: String,
        mimeType: String
    ) throws -> AttachmentRef? {
        guard !isReKeying else { throw AppStateError.vaultBusy }
        guard let noteRepo, let attachmentRepo, let key = keyManager.masterKey else { return nil }
        guard try noteRepo.get(id: noteId, key: key) != nil else { return nil }
        let filename = AttachmentFilename.safe(rawFilename)

        let ref = try Self.storeEncryptedAttachment(
            fileData, filename: filename, mimeType: mimeType, key: key, in: attachmentRepo
        )

        // Save with encrypted filename in the raw record
        try noteRepo.addAttachment(noteId: noteId, ref: ref, key: key)

        // Re-fetch so the in-memory copy carries the bumped modifiedAt —
        // DecryptedNote's Equatable ignores `attachments`, so a stale
        // modifiedAt would stop SwiftUI re-rendering the editor.
        refreshNoteFromStore(id: noteId)

        var added = ref
        added.filename = filename
        return added
    }

    /// The slow half of adding an attachment: encrypt the file and store the
    /// blob. Touches nothing of the app's state, so it can run off the main
    /// actor. The reference it returns carries the filename encrypted, and is
    /// not yet on any note.
    nonisolated static func storeEncryptedAttachment(
        _ fileData: Data,
        filename: String,
        mimeType: String,
        key: SymmetricKey,
        in attachmentRepo: AttachmentRepository
    ) throws -> AttachmentRef {
        let (ref, blob) = try AttachmentRepository.seal(fileData, filename: filename, mimeType: mimeType, key: key)
        try attachmentRepo.storeBlob(id: ref.data, mimeType: ref.mimeType, size: ref.size, data: blob)
        return ref
    }

    /// As `addAttachment(to:data:filename:mimeType:)`, with the encryption and
    /// the blob write off the main actor: up to 10 MB of AES-GCM and base64 is
    /// a hitch anyone can see. The note is looked at again afterwards, since
    /// it can be locked or archived, or the app locked, while that runs; then
    /// the blob is removed and nothing is added.
    func addAttachmentOffMain(
        to noteId: String,
        data fileData: Data,
        filename rawFilename: String,
        mimeType: String
    ) async throws -> AttachmentRef? {
        guard !isReKeying else { throw AppStateError.vaultBusy }
        guard let noteRepo, let attachmentRepo, let key = keyManager.masterKey else { return nil }
        guard try noteRepo.get(id: noteId, key: key) != nil else { return nil }
        let filename = AttachmentFilename.safe(rawFilename)

        let ref = try await Task.detached(priority: .userInitiated) {
            try AppState.storeEncryptedAttachment(
                fileData, filename: filename, mimeType: mimeType, key: key, in: attachmentRepo
            )
        }.value
        attachmentWasSealed()

        let stillWanted = !isReKeying
            && keyManager.masterKey.map { $0 == key } == true
            && ((try? noteRepo.get(id: noteId, key: key)).flatMap { $0 }.map { !$0.locked && !$0.archived && !$0.deleted } ?? false)
        guard stillWanted else {
            try? attachmentRepo.deleteBlob(id: ref.data)
            return nil
        }

        try noteRepo.addAttachment(noteId: noteId, ref: ref, key: key)
        refreshNoteFromStore(id: noteId)

        var added = ref
        added.filename = filename
        return added
    }

    func removeAttachment(from noteId: String, attachmentId: String) throws {
        guard let noteRepo, let key = keyManager.masterKey else { return }
        guard let note = try noteRepo.get(id: noteId, key: key) else { return }
        guard note.attachments.contains(where: { $0.id == attachmentId }) else { return }

        // Takes the blob too, unless something else still needs it.
        try noteRepo.removeAttachment(noteId: noteId, attachmentId: attachmentId, key: key)
        attachmentThumbnails.remove(attachmentId)
        lastDrawing.clear(id: attachmentId)

        refreshNoteFromStore(id: noteId)
    }

    /// Put new contents in place of one of a note's attachments, keeping the old
    /// one in the note's history. Returns the new attachment, its name in the clear.
    /// The case of `attachmentId` doesn't matter. Throws a `ReplaceAttachmentError`
    /// for a note that is locked, archived or gone.
    ///
    /// Synchronous on purpose: it's for saving as the app locks or goes to the
    /// background, when there may be no later.
    func replaceAttachment(
        in noteId: String, attachmentId: String, data: Data, filename rawFilename: String, mimeType: String
    ) throws -> AttachmentRef {
        guard !isReKeying else { throw AppStateError.vaultBusy }
        guard let noteRepo, let key = keyManager.masterKey else { throw AppStateError.notInitialised }
        let filename = AttachmentFilename.safe(rawFilename)

        var (new, replacedId) = try noteRepo.replaceAttachment(
            noteId: noteId, attachmentId: attachmentId, data: data, filename: filename, mimeType: mimeType, key: key
        )
        attachmentThumbnails.remove(replacedId)
        pageThumbnails.remove(replacedId)
        if DrawingFile.isDrawing(filename) { primePictures(of: new, png: data, in: noteId) }
        refreshNoteFromStore(id: noteId)

        // Text that isn't saved yet names the old one, and would put it back.
        let earlier = replacedAttachmentIds[noteId, default: [:]].mapValues { $0 == replacedId ? new.id : $0 }
        replacedAttachmentIds[noteId] = earlier.merging([replacedId: new.id]) { $1 }
        if var pending = pendingEditorNote, pending.id == noteId {
            pending.content = NoteCombining.content(pending.content, followingCopies: [replacedId: new.id])
            pending.attachments = displayedNote(id: noteId)?.attachments ?? pending.attachments
            pendingEditorNote = pending
        }

        new.filename = filename
        return new
    }

    /// The replaced attachments that text of this note should now name by their
    /// new ids. One the note lists again, after a version was restored, is left out.
    func replacedAttachments(ofNote id: String) -> [String: String] {
        guard let newIds = replacedAttachmentIds[id], let note = displayedNote(id: id) else { return [:] }
        let listed = Set(note.attachments.map(\.id))
        return newIds.filter { !listed.contains($0.key) && listed.contains($0.value) }
    }

    /// Replace the in-memory copy of a note with the current database state.
    func refreshNoteFromStore(id: String) {
        guard let noteRepo, let key = keyManager.masterKey else { return }
        guard let fresh = try? noteRepo.get(id: id, key: key) else { return }
        changeNoteInLists(id: id) { $0 = fresh }
        scheduleSearch()
        scheduleAutoSync()
    }

    // MARK: - Shared Inbox (share-extension hand-off)

    /// Convert items staged by the share extension into encrypted notes.
    /// Safe to call on every unlock/foreground — consumed items are removed.
    func importSharedInboxItems(from root: URL? = nil) {
        guard !isLocked, !isReKeying, let key = keyManager.masterKey, let noteRepo else { return }
        SharedInboxStore.removeAbandoned(in: root)

        // createNote selects the new note — imports must not steal selection.
        let previousSelection = selectedNoteId
        defer { selectedNoteId = previousSelection }

        // Files left out for their size, to say so once at the end.
        var tooLarge: [String] = []
        defer {
            if tooLarge.count > 1 {
                reportError(L.attachmentsTooLargeCount(tooLarge.count))
            } else if let filename = tooLarge.first {
                reportError(L.attachmentsTooLarge(filename))
            }
        }

        for item in SharedInboxStore.pendingItems(in: root) {
            do {
                let note: DecryptedNote
                if let resumeId = item.manifest.importedNoteId {
                    // A previous pass already created the note but failed
                    // before finishing (e.g. an attachment threw) — resume
                    // onto it instead of creating a duplicate. If the user has
                    // deleted it since, they've answered: the rest goes too.
                    guard let resumed = try noteRepo.get(id: resumeId, key: key), !resumed.deleted else {
                        SharedInboxStore.remove(item.directory)
                        continue
                    }
                    note = resumed
                } else {
                    var lines: [String] = []
                    if let text = item.manifest.text, !text.isEmpty {
                        lines.append(text)
                    }
                    lines.append(contentsOf: item.manifest.urls)
                    let content = lines.joined(separator: "\n")

                    guard let created = try createNote(content: content, tags: ["shared"]) else { continue }
                    // Persist the note id before touching attachments — if
                    // anything below throws, a retry must resume onto this
                    // note rather than creating a duplicate.
                    try SharedInboxStore.markImported(item.directory, noteId: created.id)
                    note = created
                }

                // By count: two files can share a name, and both have to arrive.
                var alreadyAttached = Dictionary(grouping: note.attachments, by: \.filename).mapValues(\.count)
                for file in item.manifest.files {
                    let name = AttachmentFilename.safe(file.filename)
                    if let count = alreadyAttached[name], count > 0 {
                        alreadyAttached[name] = count - 1
                        continue
                    }
                    let fileURL = item.directory.appendingPathComponent(file.storedName)
                    // Asked of the file system before reading: read whole, a
                    // film could get the app stopped for memory, and would
                    // again on every unlock. The rest of the item still arrives.
                    if let size = try fileURL.resourceValues(forKeys: [.fileSizeKey]).fileSize,
                       size > AttachmentLimits.maxBytes {
                        tooLarge.append(name)
                        continue
                    }
                    let data = try Data(contentsOf: fileURL)
                    try addAttachment(to: note.id, data: data, filename: file.filename, mimeType: file.mimeType)
                }
                SharedInboxStore.remove(item.directory)
            } catch {
                // Leave the item staged so a later import can retry.
                Log.debug("[SharedInbox] import failed: \(error)")
            }
        }
    }

    // MARK: - Inbox

    func loadInboxItems() async throws {
        guard let syncClient else { return }
        inboxItems = try await syncClient.listInboxItems().filter { SyncValidation.isId($0.id) }
    }

    /// Turn an inbox item into a note, then remove it from the server. The note
    /// takes the item's id, so if removing it fails, the item stays and a second
    /// try finishes the job without making another note.
    func acceptInboxItem(_ item: InboxItem) async throws {
        guard let noteRepo, let key = keyManager.masterKey, let syncClient else { return }
        if try noteRepo.getRaw(id: item.id) == nil {
            let note = try noteRepo.create(id: item.id, content: item.content, tags: item.tags, fromInbox: true, key: key)
            changeLists { notes.insert(note, at: 0) }
            scheduleAutoSync()
        }
        try await syncClient.deleteInboxItem(id: item.id)
        inboxItems.removeAll { $0.id == item.id }
    }

    func deleteInboxItem(_ item: InboxItem) async throws {
        guard let syncClient else { return }
        try await syncClient.deleteInboxItem(id: item.id)
        inboxItems.removeAll { $0.id == item.id }
    }

    func deleteAllInboxItems() async throws {
        guard let syncClient else { return }
        try await syncClient.deleteAllInboxItems()
        inboxItems.removeAll()
    }

    /// Restore a note to a previous version, attachments and all. The current
    /// state goes into history first.
    ///
    /// Files this device lacks are fetched before anything is written. If one
    /// can't be had, nothing changes unless the note lists it already: a restore
    /// mustn't leave the note missing more than it was.
    func restoreVersion(noteId: String, version: NoteVersionRecord) async throws {
        guard !isReKeying else { throw AppStateError.vaultBusy }
        guard let noteRepo, let attachmentRepo, let key = keyManager.masterKey else { return }

        let refs = try JSONDecoder().decode([AttachmentRef].self, from: Data(version.attachments.utf8))
        var fetched: [String: Data] = [:]
        var unavailable = Set<String>()
        let server = await fileServer()
        for ref in refs where try fetched[ref.data] == nil && !attachmentRepo.hasBlob(id: ref.data) {
            guard let server, case .fetched(let blob) = await VaultHealthService.fetchBlob(
                attachmentId: ref.id, blobId: ref.data, client: server, key: key
            ) else {
                // Under a changed key, nothing the server sent would open.
                try requireUnchangedKey(key)
                unavailable.insert(ref.data)
                continue
            }
            fetched[ref.data] = blob
        }
        try requireUnchangedKey(key)

        try noteRepo.restoreVersion(
            version, noteId: noteId, fetchedBlobs: fetched, from: server?.joining, unavailableBlobs: unavailable,
            key: key
        )
        refreshNoteFromStore(id: noteId)
    }

    /// For after an `await`: `key` still being the vault's, with no change under way.
    func requireUnchangedKey(_ key: SymmetricKey) throws {
        guard !isReKeying, keyManager.masterKey.map({ $0 == key }) == true else { throw AppStateError.vaultBusy }
    }

    // MARK: - Sync

    /// Refresh notes after a background (SSE-triggered) sync completes and
    /// stamp the sync timestamp. `SyncService`'s post-sync handler runs off
    /// the MainActor (it's an actor-isolated closure), so this
    /// MainActor-isolated method is the single hop point — avoids
    /// re-entering `MainActor.run` for the `await applySyncChanges()` call,
    /// which its synchronous closure can't contain. Incremental per
    /// `SyncChanges` — see `applySyncChanges(_:)`.
    func handlePostSyncCompletion(_ changes: SyncChanges, from service: SyncService) async {
        await applySyncChanges(changes)
        guard syncService === service else { return }
        if changes.hasNewConflicts { await showWaitingConflicts(of: service) }
        guard syncService === service else { return }
        if !changes.isFromFailedSync {
            lastSyncAt = Date()
            if let outcome = await service.sealedOutcome, syncService === service { account.hasSynced(outcome) }
            account.syncSucceeded()
        }
        if changes.removesManyNotes {
            notesRemovedByServer = Array(Set(notesRemovedByServer).union(changes.removedByServerIds))
        }
        if changes.clockLooksWrong {
            syncError = L.syncErrorClockAhead
        }
    }

    /// Set up the sync client. Pass `apiKey` directly after registration
    /// to avoid Keychain retrieval timing issues; otherwise reads from Keychain.
    func setupSync(apiKey providedKey: String? = nil) {
        finishDisconnecting()
        guard settings.syncEnabled else {
            Log.debug("[Sync] setupSync: settings.syncEnabled is false — skipping")
            return
        }
        guard let endpoint = settings.syncEndpoint else {
            Log.debug("[Sync] setupSync: no syncEndpoint — skipping")
            return
        }
        guard let noteRepo, let syncRepo, let versionRepo, let attachmentRepo, let savedSearchRepo else {
            Log.debug("[Sync] setupSync: repos not initialised — skipping")
            return
        }
        guard let key = keyManager.masterKey else {
            Log.debug("[Sync] setupSync: no masterKey — skipping")
            return
        }

        KeychainService.tightenAPIKey()
        let apiKey = providedKey ?? KeychainService.retrieveAPIKey()
        guard let apiKey, !apiKey.isEmpty else {
            Log.debug("[Sync] setupSync: no API key in Keychain")
            syncError = L.syncErrorNoApiKey
            return
        }
        Log.debug("[Sync] setupSync: OK — endpoint=\(endpoint)")
        let client = SyncClient(endpoint: endpoint, apiKey: apiKey)
        self.syncClient = client
        let service = SyncService(
            syncClient: client,
            noteRepo: noteRepo,
            syncRepo: syncRepo,
            versionRepo: versionRepo,
            attachmentRepo: attachmentRepo,
            savedSearchRepo: savedSearchRepo,
            key: key
        )
        self.syncService = service
        syncEnabled = true
        syncError = nil

        // Show what's waiting, wire the post-sync handler, start SSE, and run the
        // initial sync
        Task { [weak self, service] in
            await self?.showWaitingConflicts(of: service)
            await self?.follow(service)
            await self?.account.waitUntilSeen()
            await service.startSSE()
            await self?.triggerSync()
        }

        // Restart SSE immediately when the network recovers
        startNetworkMonitor()
    }

    /// Hear of what a sync stores, and save what is typed before it does.
    func follow(_ service: SyncService) async {
        await service.setPostSyncHandler { [weak self, weak service] changes in
            guard let service else { return }
            await self?.handlePostSyncCompletion(changes, from: service)
        }
        await service.setUnsavedTextHandler { [weak self] in
            _ = await self?.flushPendingEditorNote()
        }
        await service.setFailureHandler { [weak self, weak service] error in
            guard let self, let service, await syncService === service else { return }
            await account.syncFailed(error)
        }
    }

    /// Show the conflicts left from before the app was last closed, without waiting
    /// for a sync: the server may be out of reach.
    func showWaitingConflicts(of service: SyncService) async {
        let waiting = await service.pendingConflicts
        // Not after a lock, or for a service that has been let go.
        guard syncService === service else { return }
        pendingConflicts = waiting
    }

    /// Debounced background sync — coalesces rapid local edits into one
    /// sync cycle a few seconds after changes stop arriving. This runs at
    /// the state layer so it fires regardless of view lifecycle (e.g. when
    /// switching notes in the split view, where onDisappear never fires).
    func scheduleAutoSync(after delay: Duration = .seconds(3)) {
        guard syncEnabled else { return }
        autoSyncTask?.cancel()
        let pause = autoSyncPause
        autoSyncTask = Task { [weak self] in
            await pause(delay)
            guard !Task.isCancelled else { return }
            await self?.triggerSync()
        }
    }

    func triggerSync() async {
        guard let syncService else {
            Log.debug("[Sync] triggerSync: syncService is nil — aborting")
            return
        }
        guard !isSyncing else {
            Log.debug("[Sync] triggerSync: sync already in progress — skipping")
            return
        }
        // It would only be turned away. What was written goes up once that is over
        guard !account.isWorking else { return }
        Log.debug("[Sync] triggerSync: starting sync cycle")
        isSyncing = true
        syncError = nil
        syncStatusMessage = L.syncStatusSyncing

        // Captured before the single sync() call below — see the mapping
        // note there for why this still yields the correct "N new notes"
        // diff even though applySyncChanges no longer runs inline here.
        let previousCount = notes.count

        do {
            // Single entry point (jottery-dggw): route through the actor's
            // sync() instead of calling push()/pull()/finalise() directly.
            // sync() holds SyncService's own `isSyncing` guard, so a
            // concurrent SSE-triggered sync() (SyncService.startSSE()'s
            // onSyncEvent also calls sync()) now correctly serialises
            // against this UI-triggered cycle instead of racing it — the
            // previous code bypassed that guard by calling push()/pull()
            // directly, so the two paths could interleave across actor
            // suspension points.
            //
            // sync() already awaits the wired postSyncHandler
            // (AppState.setupSync() → handlePostSyncCompletion →
            // applySyncChanges + lastSyncAt) before returning, so by the
            // time we resume here `notes`/`archivedNotes` already reflect
            // this cycle's changes — this method must NOT call
            // applySyncChanges again itself, or every sync would decrypt
            // the same changed rows twice.
            let changes = try await syncService.sync()
            guard self.syncService === syncService else { return abandonSync() }
            isSyncing = false
            guard !changes.wasSkipped else {
                // Nothing ran, so nothing can be said about it. One already
                // running may have missed what prompted this, so go again after.
                syncStatusMessage = nil
                if await syncService.isSyncing { scheduleAutoSync() }
                return
            }
            lastSyncAt = Date()
            syncRetryAttempts = 0

            // Pull any conflicts detected during push
            let conflicts = await syncService.pendingConflicts
            guard self.syncService === syncService else { return abandonSync() }
            pendingConflicts = conflicts

            let diff = notes.count - previousCount
            if diff > 0 {
                syncStatusMessage = L.syncStatusNewNotes(diff)
            } else {
                syncStatusMessage = L.syncStatusUpToDate
            }
            await reportTooLarge(from: syncService)
            guard self.syncService === syncService else { return abandonSync() }

            // Refresh inbox items in the background (don't block sync completion)
            Task { [weak self] in try? await self?.loadInboxItems() }

            // Clear the status message after a few seconds (non-blocking)
            let clearMessage = syncStatusMessage
            Task { @MainActor [weak self] in
                try? await Task.sleep(for: .seconds(4))
                if self?.syncStatusMessage == clearMessage {
                    self?.syncStatusMessage = nil
                }
            }
        } catch {
            Log.debug("[Sync] triggerSync: ERROR — \(error)")
            let tooLarge = await syncService.tooLarge
            guard self.syncService === syncService else {
                // It may have stored some pages first, which nothing else loads.
                try? await loadNotes()
                return abandonSync()
            }
            syncError = [account.describe(error), tooLarge?.attachmentsMessage]
                .compactMap { $0 }.joined(separator: "\n")
            syncStatusMessage = nil
            isSyncing = false
            await account.syncFailed(error)
            if let delay = SyncRetry.delay(after: error, attempt: syncRetryAttempts) {
                syncRetryAttempts += 1
                scheduleAutoSync(after: .seconds(delay))
            }
        }
    }

    /// Force a full sync — re-downloads all notes from the server.
    func forceFullSync() async {
        guard let syncService else { return }
        isSyncing = true
        syncError = nil
        syncStatusMessage = L.syncStatusFullSyncRunning

        do {
            try await syncService.forceFullSync()
            // Single reload (jottery-vn6f): SyncService.forceFullSync() used
            // to *also* fire the wired postSyncHandler with `.fullReload`,
            // which drove its own loadNotes() via handlePostSyncCompletion →
            // applySyncChanges(.fullReload) — a second, redundant decrypt of
            // the whole vault on every force-resync. That postSyncHandler
            // call has been removed from SyncService.forceFullSync() (its
            // only caller is this method), leaving this the single reload.
            // Kept as `try` (not `try?`, unlike the removed handler-driven
            // path, which always swallowed errors) so a decrypt failure here
            // surfaces via `syncError` below instead of silently vanishing.
            // Also for a sync that's been abandoned: what it stored is behind
            // the pull cursor, so no later sync would put it in the list. While
            // locked this does nothing, and a lock drops a load under way.
            try await loadNotes()
            let conflicts = await syncService.pendingConflicts
            guard self.syncService === syncService else { return abandonSync() }
            isSyncing = false
            lastSyncAt = Date()
            pendingConflicts = conflicts
            syncStatusMessage = L.syncStatusFullSyncDone
            await reportTooLarge(from: syncService)
            guard self.syncService === syncService else { return abandonSync() }

            Task { [weak self] in try? await self?.loadInboxItems() }

            let msg = syncStatusMessage
            Task { @MainActor [weak self] in
                try? await Task.sleep(for: .seconds(4))
                if self?.syncStatusMessage == msg { self?.syncStatusMessage = nil }
            }
        } catch {
            let tooLarge = await syncService.tooLarge
            guard self.syncService === syncService else {
                // It may have stored some pages first, which nothing else loads.
                try? await loadNotes()
                return abandonSync()
            }
            syncError = [account.describe(error), tooLarge?.attachmentsMessage]
                .compactMap { $0 }.joined(separator: "\n")
            syncStatusMessage = nil
            isSyncing = false
            await account.syncFailed(error)
        }
    }

    /// For a sync whose service was let go while it ran, by a lock or by
    /// disconnecting. What it found belongs to a session that's over, and can
    /// hold filenames and note text, so none of it is shown. If there's a new
    /// session, its first sync was turned away while this one ran, so it goes now.
    private func abandonSync() {
        isSyncing = false
        syncStatusMessage = nil
        scheduleAutoSync()
    }

    /// The sync finished, but left something behind for being too large. Shown
    /// where an error is, and at once: a status message would hide it.
    private func reportTooLarge(from syncService: SyncService) async {
        guard let tooLarge = await syncService.tooLarge, self.syncService === syncService else { return }
        syncError = [syncError, tooLarge.message].compactMap { $0 }.joined(separator: "\n")
        syncStatusMessage = nil
    }

    // MARK: - Network Monitoring

    /// Observe network path changes and restart SSE only when transitioning
    /// from no-connectivity to connectivity (not on every path fluctuation).
    private func startNetworkMonitor() {
        stopNetworkMonitor()
        networkWasSatisfied = true // assume connected at start
        let monitor = NWPathMonitor()
        networkMonitor = monitor
        monitor.pathUpdateHandler = { [weak self] path in
            let satisfied = path.status == .satisfied
            Task { @MainActor [weak self] in
                guard let self else { return }
                let wasDown = !self.networkWasSatisfied
                self.networkWasSatisfied = satisfied
                // Only restart SSE on actual recovery: unsatisfied → satisfied
                guard satisfied && wasDown else { return }
                guard !self.isLocked,
                      self.backgroundedAt == nil,
                      let service = self.syncService else { return }
                await service.startSSE()
            }
        }
        monitor.start(queue: DispatchQueue(label: "jottery.network"))
    }

    private func stopNetworkMonitor() {
        networkMonitor?.cancel()
        networkMonitor = nil
    }

    // MARK: - Lifecycle

    /// Start the auto-lock clock, if it isn't already running.
    func noteEnteredBackground() {
        if backgroundedAt == nil {
            backgroundedAt = .now
        }
    }

    /// Lock if the app has been away longer than the auto-lock timeout
    /// (timeout 0 means "never"). Returns true if it did. Safe to call from
    /// more than one place on the way back: the first call decides.
    @discardableResult
    func lockIfAwayTooLong() -> Bool {
        if isLocking { return true }
        guard !isLocked, let away = backgroundedAt, keyManager.autoLockTimeout > 0,
              away.duration(to: .now) >= .seconds(keyManager.autoLockTimeout) else {
            return false
        }
        startLock()
        backgroundedAt = nil
        return true
    }

    func handleScenePhaseChange(_ phase: ScenePhase) {
        switch phase {
        case .background:
            // Genuinely backgrounded — stop SSE and record timestamp for auto-lock.
            noteEnteredBackground()
            isInBackground = true
            if !isLocked { account.wentAway() }
            saveBeforeSuspension()
            Task { await syncService?.stopSSE() }
        case .inactive:
            // Transient inactivity (Face ID prompt, notification centre, share sheet).
            // Don't stop SSE or set backgroundedAt — avoid triggering a redundant
            // SSE restart and full sync when the app returns to .active.
            //
            // A drawing is saved already, unless the app is on its way back: by the
            // time it's in the background, the web process that has to make the file
            // can be suspended.
            if !isInBackground { saveBeforeSuspension() }
        case .active:
            isInBackground = false
            // The database can't open while the device is locked (see
            // `DatabaseManager`), which a launch in the background can run into.
            if db == nil { Task { await initialise() } }
            // A reminder fires once, so coming back is when the next is set.
            Task { await refreshBackupReminder() }
            guard !isLocked, !lockIfAwayTooLong() else { return }
            let wasBackgrounded = backgroundedAt != nil
            backgroundedAt = nil
            keyManager.recordActivity()
            account.cameBack()
            importSharedInboxItems()
            reportWhatWaited()
            // Only restart SSE and sync when returning from genuine background
            if wasBackgrounded, syncService != nil {
                Task {
                    await syncService?.startSSE()
                    await triggerSync()
                }
            }
        @unknown default:
            break
        }
    }

    // MARK: - Wipe & Re-onboard

    /// Notes wiping would lose for good: every note if sync is off, or those
    /// that haven't reached the server. Needs no key, so it works while locked.
    func notesOnlyOnThisDevice() -> Int {
        guard let noteRepo else { return 0 }
        return (try? settings.syncEnabled ? noteRepo.countUnsynced() : noteRepo.countActive()) ?? 0
    }

    /// Wipe from the lock screen. Anyone holding the phone can reach that, and
    /// wrong passwords are free, so they first have to show they own the device.
    /// Returns false if they couldn't, and nothing has changed.
    @discardableResult
    func wipeAfterProvingOwnership(
        authenticate: (String) async -> Bool = DeviceOwner.authenticate
    ) async -> Bool {
        guard await authenticate(L.unlockDeleteAuthReason) else { return false }
        wipeAllData()
        return true
    }

    /// Delete everything — database, Keychain, in-memory state — so the user
    /// can start fresh as if the app was just installed.
    func wipeAllData(sharedInboxRoot: URL? = nil) {
        // Clear Keychain
        KeychainService.deleteAPIKey()
        KeychainService.deleteClientId()
        KeychainService.deleteBiometricKey()

        teardownSync()
        removeTemporaryFiles()
        // Nothing here depends on it, so nothing waits for it.
        let reminders = backupReminders
        Task.detached { await reminders.cancel() }
        SharedInboxStore.removeAll(in: sharedInboxRoot)

        // Delete database file
        let fm = FileManager.default
        if let appSupport = try? fm.url(
            for: .applicationSupportDirectory,
            in: .userDomainMask,
            appropriateFor: nil,
            create: false
        ) {
            let dbDir = appSupport.appendingPathComponent("Jottery", isDirectory: true)
            try? fm.removeItem(at: dbDir)
        }

        // Reset all in-memory state
        db = nil
        noteRepo = nil
        encryptionRepo = nil
        settingsRepo = nil
        syncRepo = nil
        versionRepo = nil
        filenameCleanup?.cancel()
        filenameCleanup = nil
        attachmentRepo = nil
        savedSearchRepo = nil
        pendingEditorNote = nil
        waitingEdits = []
        unseenMessages = []
        resetSessionState()
        showArchive = false
        searchQuery = ""
        // "Not now" was an answer about the vault that's gone: the next one
        // made on this device is offered Face ID afresh.
        defaults.removeObject(forKey: Self.faceIDDeclinedKey)
        defaults.removeObject(forKey: Self.disconnectUnfinishedKey)
        isSyncing = false
        lastSyncAt = nil
        settings = .defaults
        keyManager.lock()
        isLocked = true
        isFirstLaunch = true

        // Re-initialise so the DB is recreated fresh
        isDatabaseReady = false
        Task { await initialise() }
    }

    // MARK: - Password Change

    /// Whether changing the password leaves the notes under the key they have.
    /// It does for every vault but one in the old format: the password wraps
    /// the master key, and a change re-wraps it. Nothing is re-encrypted, so an
    /// old copy of the vault and the old password still give that key.
    var passwordChangeKeepsKey: Bool {
        (try? encryptionRepo?.get())?.envelopeVersion != nil
    }

    /// Change the vault password. With envelope encryption, only re-wraps the master key (fast).
    /// For legacy vaults, re-encrypts all notes, attachments, versions, and the verification token.
    func changePassword(currentPassword: String, newPassword: String) async throws {
        do {
            try await replacePassword(currentPassword, with: newPassword)
        } catch AppStateError.vaultBusy {
            // That one says that something will be saved later
            throw AppStateError.passwordNotChanged
        }
    }

    private func replacePassword(_ currentPassword: String, with newPassword: String) async throws {
        guard PasswordPolicy.violation(newNotesPassword: newPassword) == nil else {
            throw AppStateError.passwordTooShort
        }
        guard let encryptionRepo else {
            throw AppStateError.notInitialised
        }
        guard !isReKeying else { throw AppStateError.vaultBusy }
        guard let metadata = try encryptionRepo.get() else {
            throw AppStateError.noVault
        }

        if metadata.envelopeVersion != nil {
            // FAST PATH: envelope active — re-wrap only, no note re-encryption
            guard let deviceSaltB64 = metadata.deviceSalt,
                  let deviceSalt = Data(base64Encoded: deviceSaltB64),
                  let wrappedJSON = metadata.localWrappedMaster else {
                throw AppStateError.invalidSalt
            }

            // Verify current password by unwrapping the master key
            let currentDeviceKey = try CryptoService.deriveKey(
                password: currentPassword,
                salt: deviceSalt,
                iterations: CryptoService.defaultIterations
            )
            let wrapped = try CryptoService.parseEncryptedJSON(wrappedJSON)
            let masterKeyData: Data
            do {
                masterKeyData = try CryptoService.unwrapMasterKey(wrapped, with: currentDeviceKey)
            } catch {
                throw AppStateError.wrongPassword
            }

            // Verify with token as extra check
            if let verificationJSON = metadata.verification {
                let masterKey = SymmetricKey(data: masterKeyData)
                guard AppState.verifyWithToken(verificationJSON, key: masterKey) else {
                    throw AppStateError.wrongPassword
                }
            }

            let rewrapped = try await syncKey(under: newPassword, key: SymmetricKey(data: masterKeyData))
            let waiting = try await accountKey(masterKeyData, under: newPassword)
            // Synchronous: local re-wrap (throws on failure so the UI sees the error)
            try EnvelopeService.changePasswordLocal(
                encryptionRepo: encryptionRepo,
                newPassword: newPassword,
                masterKeyData: masterKeyData,
                replacing: metadata,
                owing: rewrapped,
                sending: waiting
            )
            pendingAccountKeyMerge?.notesPassword = newPassword

            // Synchronous: update biometric key if enabled (master key unchanged)
            if keyManager.isBiometricEnabled {
                try? keyManager.enableBiometricUnlock()
            }

            // Background: server re-wrap
            if rewrapped.joining != nil { return sendOwedKey(under: newPassword) }
            if let waiting { send(waiting) }
        } else {
            // LEGACY PATH: full re-encryption
            guard let saltData = metadata.saltData else {
                throw AppStateError.invalidSalt
            }

            // Verify current password
            guard let currentIterations = metadata.iterationCount else { throw AppStateError.invalidSalt }
            let currentKey = try await Task.detached(priority: .userInitiated) {
                try CryptoService.deriveKey(password: currentPassword, salt: saltData, iterations: currentIterations)
            }.value
            if let verificationJSON = metadata.verification {
                guard AppState.verifyWithToken(verificationJSON, key: currentKey) else {
                    throw AppStateError.wrongPassword
                }
            } else {
                guard AppState.verifyByDecryptingNote(key: currentKey, db: db) else {
                    throw AppStateError.wrongPassword
                }
            }

            // Generate new salt and derive new key
            let newSalt = CryptoService.generateSalt()
            let iterations = currentIterations
            let newKey = try await Task.detached(priority: .userInitiated) {
                try CryptoService.deriveKey(password: newPassword, salt: newSalt, iterations: iterations)
            }.value

            // Re-encrypt everything under the new key and store the new salt
            // and verification token in one transaction. If anything cannot
            // be re-encrypted, nothing changes and the old password still works.
            guard let db else { throw AppStateError.notInitialised }
            let verificationJSON = try CryptoService.serializeEncryptedJSON(
                CryptoService.encryptText(EncryptionMetadata.verificationPlaintext, key: newKey)
            )
            var newMetadata = metadata
            newMetadata.salt = newSalt.base64EncodedString()
            newMetadata.verification = verificationJSON
            let rewrapped = try await syncKey(under: newPassword, key: currentKey)
            try await performReKey(
                of: metadata, to: newKey, whenStored: { self.pendingAccountKeyMerge?.notesPassword = newPassword }
            ) { [newMetadata] in
                try VaultReKeyService.reKey(
                    database: db, from: currentKey, to: newKey, newMetadata: newMetadata, owing: rewrapped
                )
            }
            if rewrapped.joining != nil { return sendOwedKey(under: newPassword) }

            // Try envelope migration after legacy password change. Not while the user is asked about the
            // account's key: that is wrapped with the old password until they answer.
            if settings.syncEnabled, pendingAccountKeyMerge == nil {
                Task { [newMetadata] in
                    await EnvelopeService.tryEnvelopeSetup(
                        appState: self,
                        password: newPassword,
                        masterKey: newKey,
                        vault: newMetadata
                    )
                }
            }
        }
    }

    /// The key of the sealed account that this device has joined, and the one that it has pending, wrapped with
    /// a new notes password. `key` is the vault's of now.
    private func syncKey(under newPassword: String, key: SymmetricKey) async throws -> SyncKeyRewrapped {
        guard let db else { return .notJoined }
        return try await SealedVaultService.rewrapped(db: db, key: key, password: newPassword)
    }

    /// Send what the change of the password left the server owed. If that fails, the next sync does it.
    private func sendOwedKey(under newPassword: String) {
        forgetSealedKeySending()
        guard settings.syncEnabled else { return }
        keySending = Task { [syncService, sealedKeySendings] in
            do {
                guard let syncService else { throw SealedSyncStop.offline }
                let vault = try await syncService.sealedVault()
                var result = try await vault.sendOwedKey(password: newPassword)
                // The account may have the pending key instead
                if [.vaultChanged, .nothingOwed].contains(result) {
                    let ofPending = try await vault.sendPendingKey(password: newPassword)
                    if ofPending != .nothingOwed { result = ofPending }
                }
                guard sealedKeySendings == self.sealedKeySendings else { return }
                sealedKeySending = result
                if result == .passwordChangedElsewhere { account.passwordWasChangedElsewhere() } else { account.showPassword() }
            } catch SealedSyncStop.left {
                // Nothing is owed to an account that was left
            } catch {
                Log.debug("[Sealed] the server is still owed the key under the new password: \(error)")
                // A later change sends its own, and says what becomes of it
                guard sealedKeySendings == self.sealedKeySendings else { return }
                reportError(L.changePasswordServerKeyPending, duration: .seconds(8))
            }
        }
    }

    // MARK: - Re-keying the Vault

    /// Move the whole vault onto `newKeyData` and make it this device's key,
    /// wrapped locally under `notesPassword`. All or nothing: if anything
    /// cannot be re-encrypted, nothing changes and this throws
    /// (`VaultReKeyService.ReKeyError`).
    ///
    /// Used to merge this device's notes into an account that already has a
    /// different key, and when a legacy vault moves onto the account's key. With
    /// `isNewToServer`, the server is sent that key under `notesPassword`, as it has it under another.
    @discardableResult
    func switchVaultToMasterKey(
        _ newKeyData: Data,
        notesPassword: String,
        isNewToServer: Bool = false
    ) async throws -> VaultReKeyService.Summary {
        guard let db, let encryptionRepo, let oldKey = keyManager.masterKey,
              let current = try encryptionRepo.get() else {
            throw AppStateError.notInitialised
        }
        let newKey = SymmetricKey(data: newKeyData)
        let newMetadata = try await Task.detached(priority: .userInitiated) {
            try EnvelopeService.envelopeMetadata(for: newKeyData, localPassword: notesPassword, current: current)
        }.value
        let waiting = isNewToServer ? try await accountKey(newKeyData, under: notesPassword) : nil
        let summary = try await performReKey(of: current, to: newKey) {
            try VaultReKeyService.reKey(database: db, from: oldKey, to: newKey, newMetadata: newMetadata, sending: waiting)
        }
        Log.debug("[ReKey] Vault moved to a new master key: \(summary)")
        if let waiting { send(waiting) }
        return summary
    }

    /// Run `reKey` with sync stopped, then switch to `newKey`. A running sync
    /// service captured the old key, so anything it pushed or pulled after the
    /// re-key commits would be under the wrong key: pushing old ciphertext and
    /// clearing the "needs sync" flag the re-key just set, or writing pulled
    /// tags under the old key. Sync is restarted afterwards on the new key.
    ///
    /// `vault` is what the new metadata was made from. If the vault has got another password or key since,
    /// nothing changes. `whenStored` is for what has to be so before anything else can use the vault again.
    @discardableResult
    private func performReKey(
        of vault: EncryptionMetadata,
        to newKey: SymmetricKey,
        whenStored: () -> Void = {},
        _ reKey: @escaping @Sendable () throws -> VaultReKeyService.Summary
    ) async throws -> VaultReKeyService.Summary {
        guard !isReKeying, let encryptionRepo else { throw AppStateError.vaultBusy }
        // It can't be saved while the sync is waited for
        flushPendingEditorNote()
        // Before that wait, or a second re-key would find sync stopped, and overtake this one. From here on,
        // the account's key isn't set up either (`EnvelopeService.tryEnvelopeSetup`)
        isReKeying = true
        let syncWasRunning = syncService != nil
        guard await stopSyncForKeyChange() else {
            isReKeying = false
            if syncWasRunning { setupSync() }
            throw AppStateError.syncBusy
        }
        let summary: VaultReKeyService.Summary
        do {
            // Every note and blob, so never on the main thread.
            summary = try await Task.detached(priority: .userInitiated) { [willReKey] in
                await willReKey?()
                guard try encryptionRepo.get()?.hasSameLock(as: vault) == true else { throw AppStateError.vaultBusy }
                return try reKey()
            }.value
        } catch {
            isReKeying = false
            if syncWasRunning { setupSync() }
            throw error
        }
        whenStored()
        // Nothing can run between these two: saving reopens with the key in place.
        isReKeying = false
        await didChangeMasterKey(to: newKey, restartSync: syncWasRunning)
        return summary
    }

    /// How long a key change waits for a sync in progress.
    @ObservationIgnored var syncShutdownTimeout: Duration = .seconds(30)

    /// Runs just before re-encrypting. Tests hold a re-key here, as on a small
    /// vault it's over too quickly to do anything during it.
    @ObservationIgnored var willReKey: (@Sendable () async -> Void)?

    /// Detach the sync service so nothing new can start, and wait for a sync
    /// in progress to finish. False if one was still running at the deadline.
    private func stopSyncForKeyChange() async -> Bool {
        guard let service = syncService else { return true }
        syncService = nil
        return await service.shutDown(timeout: syncShutdownTimeout)
    }

    /// After the vault has been re-encrypted under `newKey`: use it from now
    /// on, refresh Face ID's copy, restart sync if it was running, and reload.
    ///
    /// Face ID stores the master key itself, so without the refresh the next
    /// Face ID unlock would load the old key and no note would decrypt.
    private func didChangeMasterKey(to newKey: SymmetricKey, restartSync: Bool) async {
        lastDrawing.clear()
        // It may have locked while the vault was being re-encrypted. Unlocking
        // finds the new key, so there's nothing to load, and Face ID's copy is
        // refreshed by the next password unlock.
        guard !isLocked else {
            biometricKeyNeedsRefresh = keyManager.isBiometricEnabled
            return
        }
        keyManager.masterKey = newKey
        if keyManager.isBiometricEnabled {
            try? keyManager.enableBiometricUnlock()
        }
        // An edit that was held back while this ran.
        flushPendingEditorNote()
        if restartSync {
            setupSync()
        }
        do {
            try await loadNotes()
        } catch {
            // The re-key itself succeeded; the next refresh will catch up.
            Log.debug("[ReKey] Reload after key change failed: \(error)")
        }
    }

    // MARK: - Settings

    /// The list's sort order, kept for next time.
    func setSortOrder(_ order: SortOrder) {
        var updated = settings
        updated.sort = order
        do {
            try updateSettings(updated)
        } catch {
            Log.debug("[Settings] couldn't save the sort order: \(error)")
            sortOrder = order
        }
    }

    /// Whether to offer Face ID after a password unlock. Asked once: someone who
    /// says later can still turn it on in Settings.
    static func shouldOfferFaceID(isAvailable: Bool, isEnabled: Bool, wasDeclined: Bool) -> Bool {
        isAvailable && !isEnabled && !wasDeclined
    }

    static let faceIDDeclinedKey = "faceIDOfferDeclined"

    func offerFaceIDIfUseful() {
        offersFaceID = Self.shouldOfferFaceID(
            isAvailable: keyManager.isBiometricAvailable,
            isEnabled: keyManager.isBiometricEnabled,
            wasDeclined: defaults.bool(forKey: Self.faceIDDeclinedKey)
        )
    }

    func declineFaceID() {
        defaults.set(true, forKey: Self.faceIDDeclinedKey)
    }

    func updateSettings(_ newSettings: UserSettings) throws {
        guard let settingsRepo else { return }
        settings = newSettings
        try settingsRepo.save(newSettings)
        sortOrder = newSettings.sort
        keyManager.autoLockTimeout = TimeInterval(newSettings.autoLockTimeout * 60)
    }
}

/// What `MainView` tells the user about the account's key.
enum AccountKeyNotice: Equatable {
    /// The server's copy of the key is wrapped with a password this device
    /// doesn't have, so the notes password was changed on another device.
    case passwordChangedElsewhere
    /// This vault's existing password matches the account password, so the
    /// server could open the account's key.
    case passwordMatchesAccount
}

/// The account's key, opened with the notes password, and that password,
/// held only while the user is asked whether to move the vault onto the key.
struct PendingAccountKeyMerge {
    let accountKey: Data
    /// Changes with the vault's: the user can take a while to answer.
    var notesPassword: String { didSet { hasNewPassword = true } }
    /// Whether the server's copy of the key still has an older one.
    private(set) var hasNewPassword = false

    init(accountKey: Data, notesPassword: String) {
        (self.accountKey, self.notesPassword) = (accountKey, notesPassword)
    }
}

enum AppStateError: LocalizedError, Equatable {
    case notInitialised
    case noVault
    case invalidSalt
    case wrongPassword
    /// A sync was still running when the vault's key was about to change.
    case syncBusy
    /// The vault is being re-encrypted, so nothing can be saved for the moment.
    case vaultBusy
    /// The vault was being re-encrypted, or got another password or key, as its password was to change.
    case passwordNotChanged
    /// Another call is giving the sealed account its first key. This one has sent nothing.
    case firstKeyBusy
    /// A new notes password is shorter than `PasswordPolicy` allows.
    case passwordTooShort
    /// A version can't be restored, as this file of its can't be had.
    case versionAttachmentUnavailable(filename: String)
    /// The note was deleted before the change could be made.
    case noteNotFound
    /// It was locked or archived before that.
    case noteReadOnly
    /// What is stored of it doesn't open.
    case noteUnreadable

    /// Whether what was typed in the note can only go into a new one.
    var meansNewNote: Bool { [.noteNotFound, .noteReadOnly, .noteUnreadable].contains(self) }

    var errorDescription: String? {
        switch self {
        case .notInitialised: return L.appErrorNotInitialised
        case .noVault: return L.appErrorNoVault
        case .invalidSalt: return L.appErrorInvalidSalt
        case .wrongPassword: return L.appErrorWrongPassword
        case .syncBusy: return L.appErrorSyncBusy
        case .vaultBusy: return L.vaultBusy
        case .passwordNotChanged: return L.changePasswordNotChanged
        case .firstKeyBusy: return L.appErrorFirstKeyBusy
        case .passwordTooShort: return L.notesPasswordTooShort(PasswordPolicy.minimumNotesPasswordLength)
        case .versionAttachmentUnavailable(let filename): return L.errorVersionAttachmentUnavailable(filename)
        case .noteNotFound: return L.previewNoteNotFound
        case .noteReadOnly, .noteUnreadable: return L.errorCouldntSaveNote
        }
    }
}
