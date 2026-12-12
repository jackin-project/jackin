// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import XCTest
@testable import JackinUsage

@MainActor
final class SettingsTests: XCTestCase {
    private var folder: URL!
    private let found = JackinConnectionInfo(version: "0.9.0", schema: 3)

    override func setUp() async throws {
        folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString).resolvingSymlinksInPath()
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: folder.path)
    }

    override func tearDown() async throws {
        try? FileManager.default.removeItem(at: folder)
    }

    private func executable(_ name: String, mode: Int = 0o755, in directory: URL? = nil) throws -> URL {
        let url = (directory ?? folder).appendingPathComponent(name)
        try Data("#!/bin/sh\n".utf8).write(to: url)
        try FileManager.default.setAttributes([.posixPermissions: mode], ofItemAtPath: url.path)
        return url
    }

    private func directory(_ name: String, mode: Int = 0o755) throws -> URL {
        let url = folder.appendingPathComponent(name, isDirectory: true)
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        try FileManager.default.setAttributes([.posixPermissions: mode], ofItemAtPath: url.path)
        return url
    }

    private func link(_ name: String, to destination: URL) throws -> URL {
        let url = folder.appendingPathComponent(name)
        try FileManager.default.createSymbolicLink(at: url, withDestinationURL: destination)
        return url
    }

    private func failure(_ settings: JackinConnectionSettings, trust: FileTrust = .current) -> JackinConnectionFailure? {
        if case .failure(let failure) = ValidatedJackinConnection.validate(settings, trust: trust) { failure } else { nil }
    }

    private func group(of url: URL) throws -> gid_t {
        let id = try XCTUnwrap(FileManager.default.attributesOfItem(atPath: url.path)[.groupOwnerAccountID] as? NSNumber)
        return gid_t(id.uint32Value)
    }

    private func rejection(_ commit: () throws(JackinConnectionFailure) -> Void) -> JackinConnectionFailure? {
        do throws(JackinConnectionFailure) {
            try commit()
            return nil
        } catch {
            return error
        }
    }

    func testTheJackinGroupStartsAutomaticWithASixMinuteRefresh() {
        let settings = JackinSettings(defaults: isolatedDefaults())
        XCTAssertNil(settings.binaryPath)
        XCTAssertNil(settings.configDirectory)
        XCTAssertEqual(settings.refreshInterval, .minutes6)
        XCTAssertEqual(settings.connection, JackinConnectionSettings(binaryPath: nil, configDirectory: nil))
        XCTAssertEqual(settings.validated, .success(.automatic))
    }

    func testACommittedBinarySurvivesARelaunchAndClearsBackToAutomatic() throws {
        let defaults = isolatedDefaults()
        let binary = try executable("jackin")
        let settings = JackinSettings(defaults: defaults)
        try settings.commitBinaryPath(" \(binary.path)\n")
        XCTAssertEqual(JackinSettings(defaults: defaults).binaryPath, binary.path)
        XCTAssertEqual(defaults.string(forKey: JackinSettings.binaryPathKey), binary.path)

        try settings.commitBinaryPath(nil)
        XCTAssertNil(JackinSettings(defaults: defaults).binaryPath)
        XCTAssertNil(defaults.object(forKey: JackinSettings.binaryPathKey))
    }

    func testACommittedConfigDirectorySurvivesARelaunchAndABlankEntryClearsIt() throws {
        let defaults = isolatedDefaults()
        let config = try directory("My Config")
        let settings = JackinSettings(defaults: defaults)
        try settings.commitConfigDirectory("  \(config.path) ")
        XCTAssertEqual(JackinSettings(defaults: defaults).configDirectory, config.path)
        XCTAssertEqual(defaults.string(forKey: JackinSettings.configDirectoryKey), config.path)

        try settings.commitConfigDirectory("  ")
        XCTAssertNil(defaults.object(forKey: JackinSettings.configDirectoryKey))
        XCTAssertNil(JackinSettings(defaults: defaults).connection.configDirectory)
    }

    func testAHalfTypedPathIsNeverSavedSoARelaunchKeepsTheValueThatWorked() throws {
        let defaults = isolatedDefaults()
        let config = try directory("config")
        let binary = try executable("jackin")
        var commits: [JackinConnectionSettings] = []
        let settings = JackinSettings(defaults: defaults)
        settings.didCommit = { commits.append($0) }
        try settings.commitConfigDirectory(config.path)
        try settings.commitBinaryPath(binary.path)
        let working = JackinConnectionSettings(binaryPath: binary.path, configDirectory: config.path)
        XCTAssertEqual(commits.last, working)

        for typed in [String(config.path.dropLast(3)), "/Users/m", "config", "~/config", "\(config.path)/.."] {
            XCTAssertEqual(rejection { () throws(JackinConnectionFailure) in try settings.commitConfigDirectory(typed) }, .configNotADirectory, typed)
        }
        for typed in [String(binary.path.dropLast(2)), "/Users/m", "jackin", folder.path] {
            XCTAssertEqual(rejection { () throws(JackinConnectionFailure) in try settings.commitBinaryPath(typed) }, .binaryNotExecutable, typed)
        }
        XCTAssertEqual(settings.connection, working)
        XCTAssertEqual(commits.count, 2, "a rejected entry commits nothing")
        XCTAssertEqual(defaults.string(forKey: JackinSettings.configDirectoryKey), config.path)
        XCTAssertEqual(defaults.string(forKey: JackinSettings.binaryPathKey), binary.path)
        let relaunched = JackinSettings(defaults: defaults)
        XCTAssertEqual(relaunched.connection, working, "a relaunch restores the value that worked")
        XCTAssertEqual(try relaunched.validated.get().configDirectory, config.path)
    }

    func testAnInvalidSavedValueShowsSettingsInvalidInsteadOfFallingBackToAutomatic() async {
        for (key, saved, expected) in [
            (JackinSettings.binaryPathKey, "bin/jackin", JackinConnectionFailure.binaryNotExecutable),
            (JackinSettings.configDirectoryKey, "config", JackinConnectionFailure.configNotADirectory),
            (JackinSettings.configDirectoryKey, folder.appendingPathComponent("gone").path, JackinConnectionFailure.configNotADirectory),
        ] {
            let defaults = isolatedDefaults()
            defaults.set(saved, forKey: key)
            let settings = JackinSettings(defaults: defaults)
            XCTAssertEqual(settings.validated, .failure(expected), saved)
            let adapter = RecordingConnection(info: found)
            let status = JackinConnectionStatus(provider: adapter)
            await status.refresh(with: settings.connection)
            XCTAssertEqual(status.detection, .settingsInvalid(expected.message), saved)
            XCTAssertTrue(adapter.detectedWith.isEmpty, saved)
            XCTAssertEqual(defaults.string(forKey: key), saved, "the saved value is left for the user to fix")
        }
    }

    func testOnlyAnExecutableFileThatNoOtherUserCanReplaceIsAccepted() throws {
        let runnable = try executable("runnable")
        let shared = try directory("shared", mode: 0o775)
        let open = try directory("open", mode: 0o777)
        let notExecutable = [
            try executable("plain", mode: 0o644).path, folder.path, folder.appendingPathComponent("missing").path,
            try link("broken", to: folder.appendingPathComponent("gone")).path, "jackin", "", "../bin/jackin",
            "\(folder.path)/../\(folder.lastPathComponent)/runnable",
        ]
        for path in notExecutable {
            XCTAssertEqual(failure(JackinConnectionSettings(binaryPath: path)), .binaryNotExecutable, path)
        }
        let group = try executable("group", mode: 0o775)
        let world = try executable("world", mode: 0o757)
        let inShared = try executable("jackin", in: shared)
        let inOpen = try executable("jackin", in: open)
        let replaceable = [
            (group, group), (world, world), (inShared, shared), (inOpen, open), (try link("shared-link", to: inShared), shared),
        ]
        for (binary, offending) in replaceable {
            let rejected = failure(JackinConnectionSettings(binaryPath: binary.path))
            XCTAssertEqual(rejected, .binaryNotTrusted(at: offending.path), binary.path)
            XCTAssertTrue(rejected?.message.contains(offending.path) == true, "the message names \(offending.path)")
        }

        let linked = try link("link", to: runnable)
        let valid = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: "  \(linked.path)\n")).get()
        XCTAssertEqual(valid.binaryPath, runnable.path, "jackin runs the file that was checked, not the link")
    }

    func testAFileAndFolderOnlyAnAdminGroupCanWriteAreTrustedButOtherGroupsAreNot() throws {
        let adminOwned = try directory("admin", mode: 0o775)
        let adminBinary = try executable("jackin", mode: 0o775, in: adminOwned)
        for url in [adminOwned, adminBinary] {
            guard chown(url.path, uid_t.max, 80) == 0 else { throw XCTSkip("this user is not in the admin group") }
        }
        XCTAssertEqual(failure(JackinConnectionSettings(binaryPath: adminBinary.path)), .binaryNotTrusted(at: adminBinary.path))
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: adminBinary.path)
        XCTAssertEqual(try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: adminBinary.path)).get().binaryPath, adminBinary.path)

        let staffGroup = try directory("staff", mode: 0o775)
        let staffBinary = try executable("jackin", mode: 0o775, in: staffGroup)
        XCTAssertEqual(failure(JackinConnectionSettings(binaryPath: staffBinary.path)), .binaryNotTrusted(at: staffGroup.path))
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: staffBinary.path)
        XCTAssertEqual(failure(JackinConnectionSettings(binaryPath: staffBinary.path)), .binaryNotTrusted(at: staffGroup.path))

        let openAncestor = try directory("open-ancestor", mode: 0o777)
        let nestedDir = openAncestor.appendingPathComponent("nested")
        try FileManager.default.createDirectory(at: nestedDir, withIntermediateDirectories: true)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: nestedDir.path)
        let nestedBinary = try executable("jackin", mode: 0o755, in: nestedDir)
        XCTAssertEqual(failure(JackinConnectionSettings(binaryPath: nestedBinary.path)), .binaryNotTrusted(at: openAncestor.path))

        let safeDir = try directory("safe", mode: 0o755)
        let realBinary = try executable("real-jackin", mode: 0o755, in: safeDir)
        let hopLink = openAncestor.appendingPathComponent("hop")
        try FileManager.default.createSymbolicLink(at: hopLink, withDestinationURL: realBinary)
        let chainedLink = safeDir.appendingPathComponent("chained-jackin")
        try FileManager.default.createSymbolicLink(at: chainedLink, withDestinationURL: hopLink)
        XCTAssertEqual(failure(JackinConnectionSettings(binaryPath: chainedLink.path)), .binaryNotTrusted(at: openAncestor.path))

        let dirLink = safeDir.appendingPathComponent("dir-link")
        try FileManager.default.createSymbolicLink(at: dirLink, withDestinationURL: openAncestor)
        XCTAssertEqual(failure(JackinConnectionSettings(binaryPath: dirLink.appendingPathComponent("hop").path)), .binaryNotTrusted(at: openAncestor.path))
    }

    func testTheDefaultTrustIsTheCurrentUserAndTheRootAndAdminGroups() {
        XCTAssertEqual(FileTrust.current, FileTrust(ownerUID: getuid(), groups: [0, 80]))
    }

    func testOnlyAFileTheTrustedUserOrRootOwnsIsAccepted() throws {
        try XCTSkipIf(getuid() == 0, "root owns every file")
        let mine = try executable("jackin")
        let theirs = FileTrust(ownerUID: getuid() &+ 1, groups: FileTrust.current.groups)
        XCTAssertNil(failure(JackinConnectionSettings(binaryPath: mine.path)))
        let rejected = failure(JackinConnectionSettings(binaryPath: mine.path), trust: theirs)
        XCTAssertTrue(rejected?.message.contains("must be owned by you or root") == true)
        XCTAssertNil(failure(JackinConnectionSettings(binaryPath: "/bin/sh"), trust: theirs), "root owns /bin/sh and /bin")
        XCTAssertEqual(try ValidatedJackinConnection.binaryPath("/bin/sh", trust: theirs), "/bin/sh")
    }

    func testOnlyAGroupInTheTrustedSetMayWriteTheFolderAndNeverTheExecutableFile() throws {
        let shared = try directory("shared", mode: 0o775)
        let writable = try executable("writable", mode: 0o775, in: shared)
        let sealed = try executable("sealed", mode: 0o755, in: shared)
        let owning = getgid()
        for url in [shared, writable, sealed] { XCTAssertEqual(chown(url.path, uid_t.max, owning), 0, url.path) }
        XCTAssertEqual(try group(of: shared), owning)
        let trusting = FileTrust(ownerUID: getuid(), groups: [owning])
        let strangers = FileTrust(ownerUID: getuid(), groups: [owning &+ 1])

        XCTAssertEqual(failure(JackinConnectionSettings(binaryPath: writable.path), trust: trusting), .binaryNotTrusted(at: writable.path))
        XCTAssertNil(failure(JackinConnectionSettings(binaryPath: sealed.path), trust: trusting))
        XCTAssertEqual(failure(JackinConnectionSettings(binaryPath: writable.path), trust: strangers), .binaryNotTrusted(at: shared.path))
        XCTAssertEqual(failure(JackinConnectionSettings(binaryPath: sealed.path), trust: strangers), .binaryNotTrusted(at: shared.path))
        XCTAssertEqual(failure(JackinConnectionSettings(binaryPath: sealed.path), trust: FileTrust(ownerUID: getuid(), groups: [])), .binaryNotTrusted(at: shared.path))
    }

    func testExtendedACLsGrantingWriteAccessAreRefusedUnlessTrusted() throws {
        let chmod = "/bin/chmod"
        let cleanDir = try directory("acl-clean", mode: 0o755)
        let writeFile = try executable("acl-file", mode: 0o755, in: cleanDir)
        try applyACL("everyone allow write", to: writeFile, chmod: chmod)
        XCTAssertEqual(
            failure(JackinConnectionSettings(binaryPath: writeFile.path)),
            .binaryNotTrusted(at: writeFile.path)
        )

        let readOnlyFile = try executable("acl-readonly", mode: 0o755, in: cleanDir)
        try applyACL("everyone deny write", to: readOnlyFile, chmod: chmod)
        try applyACL("everyone allow read", to: readOnlyFile, chmod: chmod)
        XCTAssertNil(failure(JackinConnectionSettings(binaryPath: readOnlyFile.path)))

        let dirtyDir = try directory("acl-dir", mode: 0o755)
        let inDirtyDir = try executable("jackin", mode: 0o755, in: dirtyDir)
        try applyACL("everyone allow add_file", to: dirtyDir, chmod: chmod)
        XCTAssertEqual(
            failure(JackinConnectionSettings(binaryPath: inDirtyDir.path)),
            .binaryNotTrusted(at: dirtyDir.path)
        )

        let adminACLDir = try directory("acl-admin-dir", mode: 0o755)
        let inAdminACLDir = try executable("jackin", mode: 0o755, in: adminACLDir)
        try applyACL("group:admin allow write", to: adminACLDir, chmod: chmod)
        XCTAssertEqual(
            failure(JackinConnectionSettings(binaryPath: inAdminACLDir.path), trust: FileTrust(ownerUID: getuid(), groups: [])),
            .binaryNotTrusted(at: adminACLDir.path)
        )
        XCTAssertNil(
            failure(JackinConnectionSettings(binaryPath: inAdminACLDir.path), trust: FileTrust(ownerUID: getuid(), groups: [80]))
        )
    }

    private func applyACL(_ rule: String, to url: URL, chmod: String) throws {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: chmod)
        process.arguments = ["+a", rule, url.path]
        try process.run()
        process.waitUntilExit()
        if process.terminationStatus != 0 {
            throw XCTSkip("filesystem does not support extended ACLs")
        }
    }

    func testTheConfigDirectoryMustBeAnExistingFolderAndReachesJackinResolved() throws {
        let config = try directory("config")
        let linked = try link("config-link", to: config)
        let file = try executable("file", mode: 0o644)
        for path in ["config", "", "/tmp/../etc", "\(config.path)/..", folder.appendingPathComponent("missing").path, file.path] {
            XCTAssertEqual(failure(JackinConnectionSettings(configDirectory: path)), .configNotADirectory, path)
        }
        let valid = try ValidatedJackinConnection.validate(JackinConnectionSettings(configDirectory: " \(linked.path)/ ")).get()
        XCTAssertEqual(valid.configDirectory, config.path)
    }

    func testWithoutAnAdapterNothingIsDetectedAndTheTestFailsWithAReason() async {
        let status = JackinConnectionStatus()
        await status.refresh(with: JackinConnectionSettings())
        XCTAssertNil(status.info)
        XCTAssertEqual(status.detection, .notFound)
        await status.runTest(with: JackinConnectionSettings())
        XCTAssertEqual(status.test, .failed("jackin is not connected."))
        XCTAssertNil(status.info)
    }

    func testTheAdapterSuppliesTheDetectedVersionAndTheTestUsesTheChosenSettings() async throws {
        let adapter = RecordingConnection(info: found)
        let status = JackinConnectionStatus(provider: adapter)
        let chosen = JackinConnectionSettings(binaryPath: try executable("jackin").path, configDirectory: "\(folder.path)/")
        let validated = try ValidatedJackinConnection.validate(chosen).get()
        await status.refresh(with: chosen)
        XCTAssertEqual(status.info, found)
        XCTAssertEqual(adapter.detectedWith, [validated])

        await status.runTest(with: chosen)
        XCTAssertEqual(adapter.tested, [validated])
        XCTAssertEqual(adapter.tested.first?.configDirectory, folder.path, "the directory reaches jackin resolved")
        XCTAssertEqual(status.test, .passed(found))

        await status.refresh(with: JackinConnectionSettings())
        XCTAssertEqual(status.test, .idle, "a result for other settings is cleared when the settings change")
    }

    func testInvalidSettingsNeverRunJackinAndShowASettingsInvalidState() async throws {
        let replaceable = try executable("jackin", mode: 0o777).path
        for (settings, expected) in [
            (JackinConnectionSettings(binaryPath: "jackin"), JackinConnectionFailure.binaryNotExecutable),
            (JackinConnectionSettings(binaryPath: "/opt/../bin/jackin"), JackinConnectionFailure.binaryNotExecutable),
            (JackinConnectionSettings(binaryPath: replaceable), JackinConnectionFailure.binaryNotTrusted(at: replaceable)),
            (JackinConnectionSettings(configDirectory: "config"), JackinConnectionFailure.configNotADirectory),
            (JackinConnectionSettings(configDirectory: "/tmp/xdg/.."), JackinConnectionFailure.configNotADirectory),
            (JackinConnectionSettings(configDirectory: folder.appendingPathComponent("missing").path), JackinConnectionFailure.configNotADirectory),
        ] {
            let adapter = RecordingConnection(info: found)
            let status = JackinConnectionStatus(provider: adapter)
            await status.runTest(with: settings)
            XCTAssertEqual(status.test, .failed(expected.message), "\(settings)")
            await status.refresh(with: settings)
            XCTAssertEqual(status.detection, .settingsInvalid(expected.message), "\(settings)")
            XCTAssertNil(status.info)
            XCTAssertTrue(adapter.tested.isEmpty && adapter.detectedWith.isEmpty, "jackin was asked to run with \(settings)")
        }
    }

    func testAFailedTestKeepsTheLastDetectedInfoAndReportsTheMessage() async {
        let adapter = RecordingConnection(info: found, failure: "No such file")
        let status = JackinConnectionStatus(provider: adapter)
        await status.refresh(with: JackinConnectionSettings())
        await status.runTest(with: JackinConnectionSettings())
        XCTAssertEqual(status.test, .failed("No such file"))
        XCTAssertEqual(status.info, found)
    }

    func testAResultForOlderSettingsNeverReplacesTheStateOfNewerOnes() async throws {
        let hold = Hold()
        let status = JackinConnectionStatus(provider: HeldConnection(hold: hold, info: found))
        let held = JackinConnectionSettings(configDirectory: folder.path)
        let detection = Task { await status.refresh(with: held) }
        await hold.waitForHeld(1)
        await status.refresh(with: JackinConnectionSettings(binaryPath: "bin/jackin"))
        XCTAssertEqual(status.detection, .settingsInvalid(JackinConnectionFailure.binaryNotExecutable.message))
        await hold.release()
        await detection.value
        XCTAssertEqual(status.detection, .settingsInvalid(JackinConnectionFailure.binaryNotExecutable.message), "the older detection is dropped")

        let test = Task { await status.runTest(with: held) }
        await hold.waitForHeld(2)
        XCTAssertEqual(status.test, .running)
        await status.refresh(with: JackinConnectionSettings())
        XCTAssertEqual(status.test, .idle)
        XCTAssertEqual(status.detection, .found(found))
        await hold.release()
        await test.value
        XCTAssertEqual(status.test, .idle, "a test of settings that changed reports nothing")
    }

    func testACommittedChangeReRunsDetectionAndSyncsAccountsWhileAnInvalidSettingRunsNothing() async throws {
        let defaults = isolatedDefaults()
        defaults.set("bin/jackin", forKey: JackinSettings.binaryPathKey)
        let message = JackinConnectionFailure.binaryNotExecutable.message
        let work = Account(kind: .claude, label: "Work")
        let adapter = RecordingConnection(info: found)
        let container = AppContainer(
            source: RecordingSource(accountList: [work]), scripts: RecordingScripts(),
            detailsSource: RecordingDetails(), connection: adapter, defaults: defaults
        )
        await container.refreshNow()
        await container.connection.refresh(with: container.jackin.connection)
        XCTAssertEqual(container.connection.detection, .settingsInvalid(message))
        XCTAssertTrue(container.accounts.isEmpty, "no account was read while the settings were invalid")

        let account = UUID()
        await container.details.load(account)
        XCTAssertEqual(container.details.status(for: account), .failed)
        XCTAssertEqual(container.details.failure(for: account, in: container.dataStore.concealed), message)
        XCTAssertEqual(rejectedAction { () throws(TerminalActionFailure) in try container.terminalRunner.copyCommand(for: .connect(.claude)) }, .script(message))
        let runtime = SourceRuntime(account: work, descriptors: [], source: RecordingSource(accountList: [])) {
            container.jackin.validated
        }
        let refreshed = await runtime.refresh()
        XCTAssertEqual(refreshed.failure?.message, message)
        XCTAssertTrue(adapter.detectedWith.isEmpty)

        try container.jackin.commitBinaryPath(nil)
        try await waitUntil { container.connection.detection == .found(self.found) && container.accounts == [work] }
        XCTAssertEqual(adapter.detectedWith, [.automatic])
    }

    func testPrivacyModeMasksAnAccountNameInsideAConnectionPathAndTheFailureNamingIt() async throws {
        let label = "Quillfeather"
        let home = try directory(label, mode: 0o777)
        let binary = try executable("jackin", in: home).path
        let failureText = try XCTUnwrap(failure(JackinConnectionSettings(binaryPath: binary))?.message)
        XCTAssertTrue(failureText.contains(label))

        let defaults = isolatedDefaults()
        let container = AppContainer(source: RecordingSource(accountList: [Account(kind: .claude, label: label)]), defaults: defaults)
        await container.refreshNow()
        let texts = [failureText, binary, home.path]
        let before = JackinSettingsTexts(scrubber: container.dataStore.concealed.scrubber)
        XCTAssertEqual(texts.map(before.failure), texts, "nothing is hidden while Privacy Mode is off")
        XCTAssertEqual(before.binary(binary), binary)

        container.hideFromScreenShare.isEnabled = true
        let hidden = JackinSettingsTexts(scrubber: container.dataStore.concealed.scrubber)
        for text in texts.map(hidden.failure) + [hidden.binary(binary), hidden.configDirectory(draft: home.path, saved: nil)].compactMap({ $0 }) {
            XCTAssertFalse(text.contains(label), text)
            XCTAssertTrue(text.contains(AccountConcealment.mask), text)
        }
    }

    private func rejectedAction(_ action: () throws(TerminalActionFailure) -> Void) -> TerminalActionFailure? {
        do throws(TerminalActionFailure) {
            try action()
            return nil
        } catch {
            return error
        }
    }

    func testTheRefreshIntervalOffersSixTenFifteenAndThirtyMinutes() {
        XCTAssertEqual(RefreshInterval.allCases.map(\.rawValue), [6, 10, 15, 30])
        XCTAssertEqual(RefreshInterval.allCases.map(\.interval), [360, 600, 900, 1800])
        XCTAssertEqual(RefreshInterval.allCases.map(\.label), ["6 min", "10 min", "15 min", "30 min"])
    }

    func testEachRefreshIntervalIsSavedAndRestored() {
        let defaults = isolatedDefaults()
        let settings = JackinSettings(defaults: defaults)
        for interval in RefreshInterval.allCases {
            settings.refreshInterval = interval
            XCTAssertEqual(defaults.object(forKey: "jackinusage.jackin.refreshMinutes") as? Int, interval.rawValue)
            XCTAssertEqual(JackinSettings(defaults: defaults).refreshInterval, interval)
        }
    }

    func testASavedIntervalOutsideTheOffersFallsBackToSixMinutes() {
        let defaults = isolatedDefaults()
        defaults.set(7, forKey: "jackinusage.jackin.refreshMinutes")
        XCTAssertEqual(JackinSettings(defaults: defaults).refreshInterval, .minutes6)
        defaults.set("ten", forKey: "jackinusage.jackin.refreshMinutes")
        XCTAssertEqual(JackinSettings(defaults: defaults).refreshInterval, .minutes6)
    }

    func testTheSpendFirstThresholdDefaultsToADayOffersTheDefaultAndIsSaved() {
        let defaults = isolatedDefaults()
        let store = WidgetDataStore.forTesting([], defaults: defaults)
        XCTAssertEqual(store.spendLeadHours, 24)
        XCTAssertTrue(WidgetDataStore.spendLeadOptions.contains(WidgetDataStore.defaultSpendLeadHours))
        for hours in WidgetDataStore.spendLeadOptions {
            store.spendLeadHours = hours
            XCTAssertEqual(WidgetDataStore.forTesting([], defaults: defaults).spendLead, TimeInterval(hours) * 3600)
        }
        XCTAssertEqual(defaults.object(forKey: "jackinusage.alerts.spendLeadHours") as? Int, WidgetDataStore.spendLeadOptions.last)
    }
}

private actor Hold {
    private var waiters: [CheckedContinuation<Void, Never>] = []
    private var held = 0

    func wait() async {
        held += 1
        await withCheckedContinuation { waiters.append($0) }
    }

    func waitForHeld(_ count: Int) async {
        for _ in 0..<400 where held < count {
            try? await Task.sleep(for: .milliseconds(5))
        }
    }

    func release() {
        waiters.forEach { $0.resume() }
        waiters = []
    }
}

private struct HeldConnection: JackinConnectionProviding {
    let hold: Hold
    let info: JackinConnectionInfo

    func detected(_ connection: ValidatedJackinConnection) async -> JackinConnectionInfo? {
        if connection.configDirectory != nil { await hold.wait() }
        return info
    }

    func test(_ connection: ValidatedJackinConnection) async -> Result<JackinConnectionInfo, JackinConnectionFailure> {
        await hold.wait()
        return .success(info)
    }
}

private struct RecordingSource: UsageSource {
    let accountList: [Account]

    func accounts(using connection: ValidatedJackinConnection) async -> [Account] { accountList }

    func descriptors(for account: Account, using connection: ValidatedJackinConnection) async -> [WidgetDescriptor] { [] }

    func snapshot(for account: Account, using connection: ValidatedJackinConnection) async -> Result<ProviderSnapshot, RefreshFailure> {
        .failure(RefreshFailure("No usage."))
    }
}

private struct RecordingScripts: TerminalScriptProviding {
    var isAvailable: Bool { true }

    func script(for request: TerminalScriptRequest, using connection: ValidatedJackinConnection) throws(TerminalActionFailure) -> TerminalScript {
        throw .notInstalled
    }
}

private struct RecordingDetails: AccountDetailsProviding {
    func details(for account: UUID, using connection: ValidatedJackinConnection) async throws -> JackinDetailsInput {
        throw AccountDetailsUnavailable()
    }
}

private final class RecordingConnection: JackinConnectionProviding, @unchecked Sendable {
    private let info: JackinConnectionInfo
    private let failure: String?
    private let lock = NSLock()
    private var testCalls: [ValidatedJackinConnection] = []
    private var detectCalls: [ValidatedJackinConnection] = []

    init(info: JackinConnectionInfo, failure: String? = nil) {
        self.info = info
        self.failure = failure
    }

    var tested: [ValidatedJackinConnection] { lock.withLock { testCalls } }
    var detectedWith: [ValidatedJackinConnection] { lock.withLock { detectCalls } }

    func detected(_ connection: ValidatedJackinConnection) async -> JackinConnectionInfo? {
        lock.withLock { detectCalls.append(connection) }
        return info
    }

    func test(_ connection: ValidatedJackinConnection) async -> Result<JackinConnectionInfo, JackinConnectionFailure> {
        lock.withLock { testCalls.append(connection) }
        return failure.map { .failure(JackinConnectionFailure(message: $0)) } ?? .success(info)
    }
}
