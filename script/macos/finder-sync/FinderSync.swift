import AppKit
import Darwin
import FinderSync
import Foundation
import os

@objc(ArkeXFinderSyncPrincipal)
final class FinderSync: FIFinderSync {
    private static let logger = Logger(
        subsystem: "com.arkex.app.finder-sync",
        category: "FinderSync"
    )

    private static let appGroupInfoKey = "ArkeXFinderApplicationGroup"
    private static let appGroupSuffix = ".com.arkex.finder"
    private static let scopesFileName = "finder-shelf-scopes.json"
    private static let inboxDirectoryName = "finder-shelf-inbox"
    private static let reloadScopeNotification = Notification.Name(
        "com.arkex.app.finder-sync.scopes-changed"
    )
    private static let wakeURL = URL(string: "arkex-finder-shelf://wake")!

    private static let protocolVersion = 1
    private static let maxScopeFileBytes: Int64 = 262_144
    private static let maxScopeRoots = 64
    private static let maxBatchPaths = 500
    private static let maxBatchFileBytes = 1_048_576
    private static let maxPathBytes = 4096
    private static let maxPendingInboxFiles = 64
    private static let fallbackRefreshInterval: TimeInterval = 5.0

    private struct ScopeDocument: Decodable {
        let version: Int
        let roots: [String]
    }

    private struct InboxBatchDocument: Encodable {
        let version: Int
        let paths: [String]
    }

    private struct FileFingerprint: Equatable {
        let exists: Bool
        let dev: dev_t
        let ino: ino_t
        let size: off_t
        let mtimeSec: Int
        let mtimeNsec: Int

        static let missing = FileFingerprint(
            exists: false,
            dev: 0,
            ino: 0,
            size: 0,
            mtimeSec: 0,
            mtimeNsec: 0
        )
    }

    private var scopeObserver: NSObjectProtocol?
    private var refreshTimer: Timer?
    private var lastScopeFingerprint: FileFingerprint?
    private var lastAppliedRoots: Set<URL> = []

    override init() {
        super.init()

        // Always assign directoryURLs at startup; an empty set monitors zero directories.
        FIFinderSyncController.default().directoryURLs = []
        reloadMonitoredDirectories(force: true)

        scopeObserver = DistributedNotificationCenter.default().addObserver(
            forName: Self.reloadScopeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.reloadMonitoredDirectories(force: true)
        }

        let timer = Timer(
            timeInterval: Self.fallbackRefreshInterval,
            repeats: true
        ) { [weak self] _ in
            self?.reloadMonitoredDirectories(force: false)
        }
        timer.tolerance = 1.0
        RunLoop.main.add(timer, forMode: .common)
        refreshTimer = timer
    }

    deinit {
        refreshTimer?.invalidate()
        if let scopeObserver {
            DistributedNotificationCenter.default().removeObserver(scopeObserver)
        }
    }

    override func beginObservingDirectory(at url: URL) {
        Self.logger.debug("Begin observing directory in configured Finder Sync scope")
    }

    override func endObservingDirectory(at url: URL) {
        Self.logger.debug("End observing directory in configured Finder Sync scope")
    }

    override func menu(for menuKind: FIMenuKind) -> NSMenu? {
        guard menuKind == .contextualMenuForItems else {
            return nil
        }

        reloadMonitoredDirectories(force: false)

        let selectedPaths = validatedSelectedPaths()
        guard !selectedPaths.isEmpty else {
            return nil
        }

        let rootMenu = NSMenu(title: "")
        let parentItem = NSMenuItem(title: "ArkeX", action: nil, keyEquivalent: "")
        let submenu = NSMenu(title: "ArkeX")

        let addToShelfTitle = NSLocalizedString(
            "add_to_shelf",
            tableName: nil,
            bundle: Bundle(for: FinderSync.self),
            value: "Add to Shelf",
            comment: "Finder submenu action to add selected items to the ArkeX Shelf"
        )
        let addToShelfItem = NSMenuItem(
            title: addToShelfTitle,
            action: #selector(addToShelf(_:)),
            keyEquivalent: ""
        )
        addToShelfItem.target = self
        submenu.addItem(addToShelfItem)

        parentItem.submenu = submenu
        rootMenu.addItem(parentItem)
        return rootMenu
    }

    @objc func addToShelf(_ sender: AnyObject?) {
        reloadMonitoredDirectories(force: false)

        let selectedPaths = validatedSelectedPaths()
        guard !selectedPaths.isEmpty else {
            return
        }

        guard let containerURL = resolveAppGroupContainerURL() else {
            Self.logger.error("App Group container unavailable; skipping Shelf handoff")
            return
        }

        let inboxURL = containerURL.appendingPathComponent(
            Self.inboxDirectoryName,
            isDirectory: true
        )
        guard ensureInboxDirectory(at: inboxURL) else {
            return
        }

        let pendingCount = countPendingInboxFiles(in: inboxURL)
        if pendingCount >= Self.maxPendingInboxFiles {
            Self.logger.warning("Inbox reached pending batch cap (\(Self.maxPendingInboxFiles)); waking host without enqueueing")
            wakeHostApp(batchItemCount: 0)
            return
        }

        guard writeBatchAtomically(paths: selectedPaths, in: inboxURL) else {
            return
        }

        wakeHostApp(batchItemCount: selectedPaths.count)
    }

    private func reloadMonitoredDirectories(force: Bool) {
        guard let containerURL = resolveAppGroupContainerURL() else {
            applyMonitoredDirectories([])
            return
        }

        let scopeFileURL = containerURL.appendingPathComponent(
            Self.scopesFileName,
            isDirectory: false
        )
        let fingerprint = fileFingerprint(at: scopeFileURL)
        if !force && fingerprint == lastScopeFingerprint {
            return
        }
        lastScopeFingerprint = fingerprint

        guard fingerprint.exists else {
            applyMonitoredDirectories([])
            return
        }

        guard Int64(fingerprint.size) <= Self.maxScopeFileBytes else {
            Self.logger.warning("Scope file exceeded maximum allowed byte size; clearing monitored scope")
            applyMonitoredDirectories([])
            return
        }

        let data: Data
        do {
            data = try Data(contentsOf: scopeFileURL, options: .mappedIfSafe)
        } catch {
            let nsError = error as NSError
            Self.logger.error(
                "Failed to read scope file domain=\(nsError.domain, privacy: .public) code=\(nsError.code)"
            )
            applyMonitoredDirectories([])
            return
        }

        guard Int64(data.count) <= Self.maxScopeFileBytes else {
            Self.logger.warning("Scope payload exceeded maximum allowed byte size; clearing monitored scope")
            applyMonitoredDirectories([])
            return
        }

        let document: ScopeDocument
        do {
            document = try JSONDecoder().decode(ScopeDocument.self, from: data)
        } catch {
            Self.logger.warning("Invalid scope JSON payload; clearing monitored scope")
            applyMonitoredDirectories([])
            return
        }

        guard document.version == Self.protocolVersion else {
            Self.logger.warning("Unsupported scope schema version \(document.version); clearing monitored scope")
            applyMonitoredDirectories([])
            return
        }

        let forbiddenRoots = Self.forbiddenScopePaths()
        var urls = Set<URL>()
        urls.reserveCapacity(min(document.roots.count, Self.maxScopeRoots))

        for rawRoot in document.roots {
            if urls.count >= Self.maxScopeRoots {
                Self.logger.warning("Scope root list truncated to \(Self.maxScopeRoots) entries")
                break
            }
            guard let normalizedURL = Self.normalizeAbsolutePath(
                rawRoot,
                isDirectory: true
            ) else {
                continue
            }
            guard !forbiddenRoots.contains(normalizedURL.path) else {
                Self.logger.warning("Rejected broad root path from Finder Sync scope")
                continue
            }
            urls.insert(normalizedURL)
        }

        applyMonitoredDirectories(urls)
    }

    private func applyMonitoredDirectories(_ urls: Set<URL>) {
        if urls == lastAppliedRoots && lastScopeFingerprint != nil {
            return
        }
        lastAppliedRoots = urls
        FIFinderSyncController.default().directoryURLs = urls
        Self.logger.info("Configured Finder Sync monitored directory count: \(urls.count)")
    }

    private func validatedSelectedPaths() -> [String] {
        guard let selectedURLs = FIFinderSyncController.default().selectedItemURLs(),
              !selectedURLs.isEmpty else {
            return []
        }

        var seen = Set<String>()
        var paths: [String] = []
        paths.reserveCapacity(min(selectedURLs.count, Self.maxBatchPaths))

        for url in selectedURLs {
            if paths.count >= Self.maxBatchPaths {
                Self.logger.warning("Selection batch truncated to \(Self.maxBatchPaths) items")
                break
            }
            guard url.isFileURL else {
                continue
            }
            guard let normalized = Self.normalizeAbsolutePath(
                url.path,
                isDirectory: false
            ) else {
                continue
            }
            let path = normalized.path
            if seen.insert(path).inserted {
                paths.append(path)
            }
        }

        return paths
    }

    private func resolveAppGroupContainerURL() -> URL? {
        guard let rawGroup = Bundle(for: FinderSync.self).object(
            forInfoDictionaryKey: Self.appGroupInfoKey
        ) as? String else {
            return nil
        }

        let groupID = rawGroup.trimmingCharacters(in: .whitespacesAndNewlines)
        guard Self.isValidAppGroupIdentifier(groupID) else {
            Self.logger.error("Invalid ArkeXFinderApplicationGroup configuration")
            return nil
        }

        return FileManager.default.containerURL(
            forSecurityApplicationGroupIdentifier: groupID
        )?.standardizedFileURL
    }

    private func ensureInboxDirectory(at inboxURL: URL) -> Bool {
        do {
            try FileManager.default.createDirectory(
                at: inboxURL,
                withIntermediateDirectories: true
            )
            return true
        } catch {
            let nsError = error as NSError
            Self.logger.error(
                "Failed to prepare inbox directory domain=\(nsError.domain, privacy: .public) code=\(nsError.code)"
            )
            return false
        }
    }

    private func countPendingInboxFiles(in inboxURL: URL) -> Int {
        guard let entries = try? FileManager.default.contentsOfDirectory(atPath: inboxURL.path) else {
            return 0
        }
        return entries.reduce(into: 0) { count, name in
            if !name.hasPrefix(".") && name.hasSuffix(".json") {
                count += 1
            }
        }
    }

    private func writeBatchAtomically(paths: [String], in inboxURL: URL) -> Bool {
        let batch = InboxBatchDocument(version: Self.protocolVersion, paths: paths)
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]

        let payload: Data
        do {
            payload = try encoder.encode(batch)
        } catch {
            Self.logger.error("Failed to encode Finder Shelf batch payload")
            return false
        }
        guard payload.count <= Self.maxBatchFileBytes else {
            Self.logger.warning("Finder Shelf batch exceeds the inbox file size limit")
            return false
        }

        let batchID = UUID().uuidString.lowercased()
        let tempURL = inboxURL.appendingPathComponent(".tmp-\(batchID).json", isDirectory: false)
        let finalURL = inboxURL.appendingPathComponent("\(batchID).json", isDirectory: false)

        do {
            try payload.write(to: tempURL, options: [.withoutOverwriting])
        } catch {
            let nsError = error as NSError
            Self.logger.error(
                "Failed to write temporary batch file domain=\(nsError.domain, privacy: .public) code=\(nsError.code)"
            )
            try? FileManager.default.removeItem(at: tempURL)
            return false
        }

        let renameResult = tempURL.path.withCString { src in
            finalURL.path.withCString { dst in
                rename(src, dst)
            }
        }
        if renameResult != 0 {
            let err = errno
            Self.logger.error("Failed to publish Finder Shelf batch errno=\(err)")
            try? FileManager.default.removeItem(at: tempURL)
            return false
        }

        return true
    }

    private func wakeHostApp(batchItemCount: Int) {
        let host = Bundle(for: FinderSync.self).bundleURL
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
        let configuration = NSWorkspace.OpenConfiguration()
        configuration.activates = false
        NSWorkspace.shared.open([Self.wakeURL], withApplicationAt: host, configuration: configuration) { _, error in
            if error == nil {
                Self.logger.info("Published Finder Shelf batch (\(batchItemCount) items) and woke host app")
            } else {
                Self.logger.error("Published Finder Shelf batch (\(batchItemCount) items) but wake URL failed")
            }
        }
    }

    private func fileFingerprint(at url: URL) -> FileFingerprint {
        var info = stat()
        let result = url.path.withCString { stat($0, &info) }
        guard result == 0 else {
            return .missing
        }
        return FileFingerprint(
            exists: true,
            dev: info.st_dev,
            ino: info.st_ino,
            size: info.st_size,
            mtimeSec: info.st_mtimespec.tv_sec,
            mtimeNsec: info.st_mtimespec.tv_nsec
        )
    }

    private static func isValidAppGroupIdentifier(_ value: String) -> Bool {
        guard value.hasSuffix(appGroupSuffix) else {
            return false
        }
        let teamPrefix = value.dropLast(appGroupSuffix.count)
        guard teamPrefix.count == 10 else {
            return false
        }
        return teamPrefix.unicodeScalars.allSatisfy { scalar in
            (scalar.value >= 48 && scalar.value <= 57) ||
                (scalar.value >= 65 && scalar.value <= 90)
        }
    }

    private static func normalizeAbsolutePath(_ rawPath: String, isDirectory: Bool) -> URL? {
        guard !rawPath.isEmpty,
              rawPath.hasPrefix("/"),
              !rawPath.utf8.contains(0),
              rawPath.utf8.count <= maxPathBytes else {
            return nil
        }
        return URL(fileURLWithPath: rawPath, isDirectory: isDirectory).standardizedFileURL
    }

    private static func forbiddenScopePaths() -> Set<String> {
        var forbidden: Set<String> = ["/", "/Volumes", "/Users"]
        if let passwd = getpwuid(getuid()), let homeCStr = passwd.pointee.pw_dir {
            let realHome = URL(
                fileURLWithPath: String(cString: homeCStr),
                isDirectory: true
            ).standardizedFileURL.path
            forbidden.insert(realHome)
        }
        return forbidden
    }
}
