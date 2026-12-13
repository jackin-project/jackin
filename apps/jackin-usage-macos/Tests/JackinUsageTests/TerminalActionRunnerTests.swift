// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import AppKit
import SwiftUI
import XCTest
@testable import JackinUsage

@MainActor
final class TerminalActionRunnerTests: XCTestCase {
    private let account = UUID(uuidString: "00000000-0000-4000-8000-000000000002")!
    private let cardID = "claude@00000000"
    private let now = Date(timeIntervalSince1970: 1_796_871_752)

    private var root: URL!
    private var directory: URL!
    private var opened: [URL] = []
    private var copied: [String] = []
    private var failsToOpen = false

    override func setUp() async throws {
        root = FileManager.default.temporaryDirectory.appending(path: "jackin-usage-tests-\(UUID().uuidString)", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        directory = root.appending(path: "actions", directoryHint: .isDirectory)
        opened = []
        copied = []
        failsToOpen = false
    }

    override func tearDown() async throws {
        try? FileManager.default.removeItem(at: root)
    }

    private struct OpenFailure: Error {}

    private struct StubScripts: TerminalScriptProviding {
        var isAvailable = true
        var fileName = "jackin-0f3a9c.command"
        var executable = "/usr/bin/true"

        func script(for request: TerminalScriptRequest, using connection: ValidatedJackinConnection) throws(TerminalActionFailure) -> TerminalScript {
            guard isAvailable else { throw .notInstalled }
            let arguments: String
            switch request {
            case .connect(let provider): arguments = "account usage connect \(provider)"
            case .reconnect(let id): arguments = "account usage reconnect \(id.uuidString.lowercased())"
            case .replaceKey(let id): arguments = "account usage replace-key \(id.uuidString.lowercased())"
            case .rename(let id, let label): arguments = "account usage rename \(id.uuidString.lowercased()) '\(label)'"
            case .remove(let id): arguments = "account usage remove \(id.uuidString.lowercased())"
            case .redeem(let id, let reset): arguments = "usage redeem \(id.uuidString.lowercased()) \(reset)"
            }
            return TerminalScript(
                fileName: fileName,
                contents: "#!/bin/sh\nrm -f -- \"$0\"\nexec \(executable) \(arguments)\n",
                displayCommand: "jackin \(arguments)"
            )
        }
    }

    private func runner(scripts: StubScripts = StubScripts(), knownAccount: Bool = true) -> TerminalActionRunner {
        TerminalActionRunner(
            scripts: scripts,
            connection: { .success(.automatic) },
            accountID: { [account, cardID] id in knownAccount && id == cardID ? account : nil },
            environment: TerminalActionRunner.Environment(
                directory: directory,
                open: { [self] url in
                    if failsToOpen { throw OpenFailure() }
                    opened.append(url)
                },
                copy: { [self] text in copied.append(text) },
                now: { [now] in now }
            )
        )
    }

    private func mode(_ url: URL) throws -> Int {
        let attributes = try FileManager.default.attributesOfItem(atPath: url.path)
        return try XCTUnwrap(attributes[.posixPermissions] as? Int) & 0o777
    }

    private func runDirectories() -> [String] {
        ((try? FileManager.default.contentsOfDirectory(atPath: directory.path)) ?? []).sorted()
    }

    private func files() -> [String] {
        runDirectories().flatMap { name in
            ((try? FileManager.default.contentsOfDirectory(atPath: directory.appending(path: name).path)) ?? []).sorted().map { "\(name)/\($0)" }
        }
    }

    func testWritesTheScriptContentsPrivatelyAndOpensIt() async throws {
        let scripts = StubScripts()
        try await runner(scripts: scripts).run(.reconnect(providerID: cardID))

        let url = try XCTUnwrap(opened.first)
        let runDirectory = url.deletingLastPathComponent()
        XCTAssertEqual(url.lastPathComponent, "jackin-0f3a9c.command", "jackin's file name is kept")
        XCTAssertEqual(runDirectory.deletingLastPathComponent().path, directory.path)
        XCTAssertTrue(runDirectory.lastPathComponent.hasPrefix(TerminalActionRunner.runDirectoryPrefix))
        XCTAssertEqual(files(), ["\(runDirectory.lastPathComponent)/jackin-0f3a9c.command"])
        XCTAssertEqual(try mode(url), 0o700, "an executable script only its owner can read or change")
        XCTAssertEqual(try mode(runDirectory), 0o700, "each run has its own private directory")
        XCTAssertEqual(try mode(directory), 0o700)
        let expected = try scripts.script(for: .reconnect(account: account), using: .automatic).contents
        XCTAssertEqual(try String(contentsOf: url, encoding: .utf8), expected)
        XCTAssertTrue(expected.contains("rm -f -- \"$0\""))
        XCTAssertEqual(opened, [url])
    }

    func testARenameLabelNeverReachesTheLogOnceItIsSubmitted() async throws {
        let label = "Quillfeather\(UUID().uuidString.prefix(8))"
        XCTAssertEqual(AppLog.redacted("rename failed for \(label)."), "rename failed for \(label).")

        try await runner().run(.rename(providerID: cardID, label: label))

        XCTAssertEqual(AppLog.redacted("rename failed for \(label)."), "rename failed for \(AccountConcealment.mask).")
    }

    func testTheScriptRemovesItselfAndRunsJackinWithTheRedeemedGrantNumber() async throws {
        let log = root.appending(path: "args.txt")
        let tool = root.appending(path: "tool.sh")
        try "#!/bin/sh\necho \"$@\" >> '\(log.path)'\n".write(to: tool, atomically: true, encoding: .utf8)
        chmod(tool.path, 0o700)

        try await runner(scripts: StubScripts(executable: tool.path)).run(.redeem(providerID: cardID, reset: 3))
        let script = try XCTUnwrap(opened.first)

        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/sh")
        process.arguments = [script.path]
        try process.run()
        process.waitUntilExit()

        XCTAssertEqual(process.terminationStatus, 0)
        XCTAssertFalse(FileManager.default.fileExists(atPath: script.path))
        XCTAssertEqual(
            try String(contentsOf: log, encoding: .utf8).trimmingCharacters(in: .whitespacesAndNewlines),
            "usage redeem 00000000-0000-4000-8000-000000000002 3"
        )
    }

    func testRenameLabelsStayOneArgumentAfterTheScriptRuns() async throws {
        let log = root.appending(path: "args.txt")
        let tool = root.appending(path: "tool.sh")
        try "#!/bin/sh\nfor argument in \"$@\"; do echo \"[$argument]\" >> '\(log.path)'; done\n".write(to: tool, atomically: true, encoding: .utf8)
        chmod(tool.path, 0o700)

        try await runner(scripts: StubScripts(executable: tool.path)).run(.rename(providerID: cardID, label: "Work"))
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/sh")
        process.arguments = [try XCTUnwrap(opened.first).path]
        try process.run()
        process.waitUntilExit()

        XCTAssertTrue(try String(contentsOf: log, encoding: .utf8).hasSuffix("[Work]\n"))
    }

    func testCopyCommandCopiesTheDisplayCommandWithoutWritingAFile() throws {
        try runner().copyCommand(for: .connect(.openaiPlatform))

        XCTAssertEqual(copied, ["jackin account usage connect openai-platform"])
        XCTAssertEqual(files(), [])
        XCTAssertFalse(FileManager.default.fileExists(atPath: directory.path))
    }

    func testAFailedOpenDeletesTheRunsFileAndDirectory() async throws {
        failsToOpen = true
        do {
            try await runner().run(.remove(providerID: cardID))
            XCTFail("expected the open to fail")
        } catch {
            guard case .open = error else { return XCTFail("\(error)") }
        }
        XCTAssertEqual(runDirectories(), [])
        XCTAssertTrue(FileManager.default.fileExists(atPath: directory.path))
    }

    func testTwoRunsWithTheSameFileNameWriteTwoDistinctFiles() async throws {
        let runner = runner()
        try await runner.run(.connect(.claude))
        try await runner.run(.connect(.codex))

        XCTAssertEqual(opened.count, 2)
        XCTAssertNotEqual(opened[0], opened[1])
        XCTAssertEqual(opened[0].lastPathComponent, opened[1].lastPathComponent)
        XCTAssertTrue(try String(contentsOf: opened[0], encoding: .utf8).contains("account usage connect claude"))
        XCTAssertTrue(try String(contentsOf: opened[1], encoding: .utf8).contains("account usage connect codex"))
        XCTAssertEqual(files().count, 2)
    }

    func testAFailedOpenOfOneRunLeavesTheOtherRunsScriptAlone() async throws {
        let runner = runner()
        try await runner.run(.connect(.claude))
        let first = try XCTUnwrap(opened.first)
        failsToOpen = true
        do {
            try await runner.run(.connect(.codex))
            XCTFail("expected the open to fail")
        } catch {
            guard case .open = error else { return XCTFail("\(error)") }
        }

        XCTAssertEqual(opened, [first])
        XCTAssertTrue(try String(contentsOf: first, encoding: .utf8).contains("account usage connect claude"))
        XCTAssertEqual(files(), ["\(first.deletingLastPathComponent().lastPathComponent)/jackin-0f3a9c.command"])
    }

    func testTheOpenedHookFiresForTheActionOnlyWhenTheOpenSucceeds() async throws {
        var started: [TerminalAction] = []
        let runner = runner()
        runner.didOpen = { started.append($0) }

        try await runner.run(.redeem(providerID: cardID, reset: 2))
        failsToOpen = true
        _ = try? await runner.run(.remove(providerID: cardID))

        XCTAssertEqual(started, [.redeem(providerID: cardID, reset: 2)])
    }

    func testThePopoverStartsWithAnInertRunner() async {
        let runner = PopoverState().terminalRunner
        XCTAssertFalse(runner.isAvailable)
        do {
            try await runner.run(.connect(.claude))
            XCTFail("expected notInstalled")
        } catch {
            XCTAssertEqual(error, .notInstalled)
        }
        do {
            try runner.copyCommand(for: .connect(.claude))
            XCTFail("expected notInstalled")
        } catch {
            XCTAssertEqual(error, .notInstalled)
        }
    }

    func testAnUnknownAccountFailsBeforeAnythingIsWritten() async {
        do {
            try await runner(knownAccount: false).run(.reconnect(providerID: cardID))
            XCTFail("expected a script failure")
        } catch {
            guard case .script = error else { return XCTFail("\(error)") }
        }
        XCTAssertFalse(FileManager.default.fileExists(atPath: directory.path))
        XCTAssertEqual(opened, [])
    }

    func testWithoutAnInstallNothingIsAvailableOrWritten() async {
        let runner = runner(scripts: StubScripts(isAvailable: false))
        XCTAssertFalse(runner.isAvailable)
        do {
            try await runner.run(.connect(.claude))
            XCTFail("expected notInstalled")
        } catch {
            XCTAssertEqual(error, .notInstalled)
        }
        XCTAssertFalse(FileManager.default.fileExists(atPath: directory.path))
    }

    func testAProviderWithoutAJackinIDCannotBeConnected() async {
        do {
            try await runner().run(.connect(.other))
            XCTFail("expected a script failure")
        } catch {
            guard case .script = error else { return XCTFail("\(error)") }
        }
    }

    func testUnsafeFileNamesAreRejectedBeforeAnyFile() async {
        for name in ["", ".command", "../escape.command", "a/b.command", "run.sh", "x.command\0y"] {
            do {
                try await runner(scripts: StubScripts(fileName: name)).run(.connect(.claude))
                XCTFail("accepted \(name.debugDescription)")
            } catch {
                guard case .script = error else { return XCTFail("\(error)") }
            }
        }
        XCTAssertFalse(FileManager.default.fileExists(atPath: directory.path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: root.appending(path: "escape.command").path))
    }

    func testALooseExistingDirectoryIsTightenedBeforeWriting() async throws {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        chmod(directory.path, 0o755)

        try await runner().run(.connect(.claude))

        XCTAssertEqual(try mode(directory), 0o700)
    }

    func testADirectoryThatIsASymlinkIsRejected() async throws {
        let elsewhere = root.appending(path: "elsewhere", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: elsewhere, withIntermediateDirectories: true)
        try FileManager.default.createSymbolicLink(at: directory, withDestinationURL: elsewhere)

        do {
            try await runner().run(.connect(.claude))
            XCTFail("expected a write failure")
        } catch {
            guard case .write = error else { return XCTFail("\(error)") }
        }
        XCTAssertEqual((try? FileManager.default.contentsOfDirectory(atPath: elsewhere.path)) ?? [], [])
    }

    func testSweepRemovesOnlyStaleRunDirectories() throws {
        try FileManager.default.createDirectory(
            at: directory, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700]
        )
        func putRun(_ name: String, age: TimeInterval) throws {
            let run = directory.appending(path: name, directoryHint: .isDirectory)
            try FileManager.default.createDirectory(at: run, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
            try "x".write(to: run.appending(path: "jackin-0f3a9c.command"), atomically: true, encoding: .utf8)
            try FileManager.default.setAttributes([.modificationDate: now.addingTimeInterval(-age)], ofItemAtPath: run.path)
        }
        try putRun("run-old", age: 2 * 3600)
        try putRun("run-fresh", age: 60)
        let notes = directory.appending(path: "notes.txt")
        try "x".write(to: notes, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.modificationDate: now.addingTimeInterval(-2 * 3600)], ofItemAtPath: notes.path)

        runner().sweep()
        XCTAssertEqual(runDirectories(), ["notes.txt", "run-fresh"])
        runner().sweep()
        XCTAssertEqual(runDirectories(), ["notes.txt", "run-fresh"])
    }

    func testSweepNeverFollowsASymlinkNamedLikeARunDirectory() throws {
        try FileManager.default.createDirectory(
            at: directory, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700]
        )
        let elsewhere = root.appending(path: "elsewhere", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: elsewhere, withIntermediateDirectories: true)
        try "keep".write(to: elsewhere.appending(path: "precious.txt"), atomically: true, encoding: .utf8)
        let link = directory.appending(path: "run-link")
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: elsewhere)
        var epoch = [timeval(tv_sec: 0, tv_usec: 0), timeval(tv_sec: 0, tv_usec: 0)]
        XCTAssertEqual(lutimes(link.path, &epoch), 0)

        runner().sweep()

        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: link.path), elsewhere.path)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: elsewhere.path), ["precious.txt"])
    }

    func testSweepLeavesAMissingDirectoryAlone() {
        runner().sweep()
        XCTAssertFalse(FileManager.default.fileExists(atPath: directory.path))
    }

    private func makeTrustedDirectory(_ name: String) throws -> URL {
        let parent = root.appending(path: name, directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: parent, withIntermediateDirectories: true)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: root.path)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: parent.path)
        return parent
    }

    private func writeTrustedBinary(_ body: String, in parent: URL, name: String = "jackin") throws -> URL {
        let url = parent.appending(path: name, directoryHint: .notDirectory)
        try Data(body.utf8).write(to: url)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: url.path)
        return url.resolvingSymlinksInPath()
    }

    private func runShellScript(_ scriptURL: URL, in workingDirectory: URL, environment: [String: String]? = nil) throws -> Int32 {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/sh")
        process.arguments = [scriptURL.path]
        process.currentDirectoryURL = workingDirectory
        if let environment {
            process.environment = environment
        }
        try process.run()
        process.waitUntilExit()
        return process.terminationStatus
    }

    private func makeLiveRunner(
        scripts: ProcessTerminalScripts,
        connection: @escaping CurrentJackinConnection
    ) -> TerminalActionRunner {
        TerminalActionRunner(
            scripts: scripts,
            connection: connection,
            accountID: { [account, cardID] id in id == cardID ? account : nil },
            environment: TerminalActionRunner.Environment(
                directory: directory,
                open: { [self] url in
                    if failsToOpen { throw OpenFailure() }
                    opened.append(url)
                },
                copy: { [self] text in copied.append(text) },
                now: { [now] in now }
            )
        )
    }

    func testProcessTerminalScriptsGeneratesExactBodiesAndDisplayCommandsForAllSixActions() async throws {
        let uuid = UUID(uuidString: "12345678-9abc-def0-1234-56789abcdef0")!
        let uuidText = "12345678-9abc-def0-1234-56789abcdef0"
        let binDir = try makeTrustedDirectory("bin")
        let argvLog = root.appending(path: "argv.txt")
        let jackin = try writeTrustedBinary("""
        #!/bin/sh
        for a in "$@"; do printf '[%s]\\n' "$a" >> '\(argvLog.path)'; done
        """, in: binDir)
        let rootPath = root.path
        let connection = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: jackin.path)).get()
        let scripts = ProcessTerminalScripts(
            trust: FileTrust(ownerUID: getuid(), groups: [0, 80, getgid()]),
            systemDirectories: [],
            environment: { ["HOME": rootPath, "PATH": ""] }
        )

        let cases: [(TerminalAction, TerminalScriptRequest, String, String, [String])] = [
            (
                .connect(.claude),
                .connect(provider: "claude"),
                "connect",
                "account usage connect -- 'claude'",
                ["[account]", "[usage]", "[connect]", "[--]", "[claude]"]
            ),
            (
                .reconnect(providerID: cardID),
                .reconnect(account: uuid),
                "reconnect",
                "account usage reconnect \(uuidText)",
                ["[account]", "[usage]", "[reconnect]", "[\(uuidText)]"]
            ),
            (
                .replaceKey(providerID: cardID),
                .replaceKey(account: uuid),
                "replace-key",
                "account usage replace-key \(uuidText)",
                ["[account]", "[usage]", "[replace-key]", "[\(uuidText)]"]
            ),
            (
                .rename(providerID: cardID, label: "Work laptop"),
                .rename(account: uuid, label: "Work laptop"),
                "rename",
                "account usage rename \(uuidText) -- 'Work laptop'",
                ["[account]", "[usage]", "[rename]", "[\(uuidText)]", "[--]", "[Work laptop]"]
            ),
            (
                .remove(providerID: cardID),
                .remove(account: uuid),
                "rm",
                "account usage rm \(uuidText)",
                ["[account]", "[usage]", "[rm]", "[\(uuidText)]"]
            ),
            (
                .redeem(providerID: cardID, reset: 3),
                .redeem(account: uuid, reset: 3),
                "redeem",
                "usage redeem \(uuidText) 3",
                ["[usage]", "[redeem]", "[\(uuidText)]", "[3]"]
            ),
        ]

        let pattern = #/^jackin-usage-(connect|reconnect|replace-key|rename|rm|redeem)-[0-9a-f]{32}\.command$/#
        let poisonedBin = try makeTrustedDirectory("poison")
        let rmMarker = root.appending(path: "poisoned-rm-ran")
        _ = try writeTrustedBinary("#!/bin/sh\ntouch '\(rmMarker.path)'\n", in: poisonedBin, name: "rm")

        let actionRunner = TerminalActionRunner(
            scripts: scripts,
            connection: { .success(connection) },
            accountID: { [uuid, cardID] id in id == cardID ? uuid : nil },
            environment: TerminalActionRunner.Environment(
                directory: directory,
                open: { [self] url in opened.append(url) },
                copy: { [self] text in copied.append(text) },
                now: { [now] in now }
            )
        )

        let one = try scripts.script(for: .remove(account: uuid), using: connection)
        let two = try scripts.script(for: .remove(account: uuid), using: connection)
        XCTAssertNotEqual(one.fileName, two.fileName)

        for (action, request, verb, command, expectedArgv) in cases {
            let generated = try scripts.script(for: request, using: connection)
            XCTAssertNotNil(generated.fileName.wholeMatch(of: pattern), generated.fileName)
            XCTAssertTrue(generated.fileName.hasPrefix("jackin-usage-\(verb)-"), generated.fileName)
            XCTAssertEqual(generated.displayCommand, "'\(jackin.path)' \(command)")
            XCTAssertEqual(generated.contents, "#!/bin/sh\n/bin/rm -f -- \"$0\"\nexec '\(jackin.path)' \(command)\n")

            opened.removeAll()
            try? FileManager.default.removeItem(at: argvLog)
            try await actionRunner.run(action)
            let written = try XCTUnwrap(opened.first)
            XCTAssertEqual(try mode(written), 0o700)
            let status = try runShellScript(written, in: root, environment: ["PATH": poisonedBin.path])
            XCTAssertEqual(status, 0)
            XCTAssertFalse(FileManager.default.fileExists(atPath: written.path))
            XCTAssertFalse(FileManager.default.fileExists(atPath: rmMarker.path))
            let recorded = try String(contentsOf: argvLog, encoding: .utf8)
                .split(whereSeparator: \.isNewline)
                .map(String.init)
            XCTAssertEqual(recorded, expectedArgv)
        }

        for invalidProvider in ["", "-bad", "Upper", String(repeating: "a", count: 41)] {
            XCTAssertThrowsError(try scripts.script(for: .connect(provider: invalidProvider), using: connection)) { error in
                guard case .script = error as? TerminalActionFailure else { return XCTFail("\(error)") }
            }
        }
        for invalidReset in [0, -1, Int(UInt32.max) + 1] {
            XCTAssertThrowsError(try scripts.script(for: .redeem(account: uuid, reset: invalidReset), using: connection)) { error in
                guard case .script = error as? TerminalActionFailure else { return XCTFail("\(error)") }
            }
        }
        XCTAssertNoThrow(try scripts.script(for: .rename(account: uuid, label: String(repeating: "é", count: 80)), using: connection))
        for invalidLabel in ["   ", "a\nb", "\u{202e}x", String(repeating: "e\u{0301}", count: 41)] {
            XCTAssertThrowsError(try scripts.script(for: .rename(account: uuid, label: invalidLabel), using: connection)) { error in
                guard case .script = error as? TerminalActionFailure else { return XCTFail("\(error)") }
            }
        }
        try FileManager.default.removeItem(at: directory)
        for badAction in [TerminalAction.redeem(providerID: cardID, reset: 0), .rename(providerID: cardID, label: "a\nb")] {
            do {
                try await actionRunner.run(badAction)
                XCTFail("Expected invalid action to throw")
            } catch {
                guard case .script = error else { return XCTFail("\(error)") }
            }
        }
        XCTAssertFalse(FileManager.default.fileExists(atPath: directory.path))
    }

    func testProcessTerminalScriptsEscapesSingleQuotesAndSpecialCharacters() async throws {
        let dirWithQuote = try makeTrustedDirectory("it's here")
        let argvLog = root.appending(path: "argv.txt")
        let envLog = root.appending(path: "env.txt")
        let jackin = try writeTrustedBinary("""
        #!/bin/sh
        for a in "$@"; do printf '[%s]\\n' "$a" >> '\(argvLog.path)'; done
        printf 'XDG_CONFIG_HOME=%s\\n' "$XDG_CONFIG_HOME" > '\(envLog.path)'
        """, in: dirWithQuote)
        let cfgDir = try makeTrustedDirectory("it's cfg $HOME").resolvingSymlinksInPath()
        let rootPath = root.path
        let connection = try ValidatedJackinConnection.validate(
            JackinConnectionSettings(binaryPath: jackin.path, configDirectory: cfgDir.path)
        ).get()
        let scripts = ProcessTerminalScripts(
            trust: FileTrust(ownerUID: getuid(), groups: [0, 80, getgid()]),
            systemDirectories: [],
            environment: { ["HOME": rootPath, "PATH": ""] }
        )
        let actionRunner = makeLiveRunner(scripts: scripts) { .success(connection) }
        let hostileLabel = "O'Brien '; touch pwned # \"$HOME\" `id` $(id) -rf"
        try await actionRunner.run(.rename(providerID: cardID, label: hostileLabel))
        let scriptURL = try XCTUnwrap(opened.first)
        let status = try runShellScript(scriptURL, in: root, environment: ["PATH": "/bin:/usr/bin"])
        XCTAssertEqual(status, 0)
        XCTAssertFalse(FileManager.default.fileExists(atPath: scriptURL.path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: root.appending(path: "pwned").path))
        let argvLines = try String(contentsOf: argvLog, encoding: .utf8)
            .split(whereSeparator: \.isNewline)
            .map(String.init)
        XCTAssertEqual(argvLines, ["[account]", "[usage]", "[rename]", "[\(account.uuidString.lowercased())]", "[--]", "[\(hostileLabel)]"])
        let envText = try String(contentsOf: envLog, encoding: .utf8)
        XCTAssertEqual(envText.trimmingCharacters(in: .whitespacesAndNewlines), "XDG_CONFIG_HOME=\(cfgDir.path)")

        let controlDir = try makeTrustedDirectory("evil\ndir")
        let controlBinary = try writeTrustedBinary("#!/bin/sh\nexit 0\n", in: controlDir)
        let controlConnection = try ValidatedJackinConnection.validate(
            JackinConnectionSettings(binaryPath: controlBinary.path, configDirectory: controlDir.path)
        ).get()
        XCTAssertThrowsError(try scripts.script(for: .remove(account: account), using: controlConnection)) { error in
            guard case .script = error as? TerminalActionFailure else { return XCTFail("\(error)") }
        }
        for badKey in ["XDG_CONFIG_HOME", "XDG_CACHE_HOME"] {
            for badValue in ["/cfg\ndir", "/cfg\n", "/cfg\u{1b}dir"] {
                let badEnvScripts = ProcessTerminalScripts(
                    trust: FileTrust(ownerUID: getuid(), groups: [0, 80, getgid()]),
                    systemDirectories: [],
                    environment: { ["HOME": rootPath, "PATH": "", badKey: badValue] }
                )
                let cleanConnection = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: jackin.path)).get()
                XCTAssertThrowsError(try badEnvScripts.script(for: .remove(account: account), using: cleanConnection)) { error in
                    XCTAssertEqual(error as? TerminalActionFailure, .script(String(localized: "The XDG directory is not printable text.")))
                }
            }
        }
    }

    func testProcessTerminalScriptsEscapesApostrophesBeforeCombiningAndJoinerScalars() async throws {
        let binDir = try makeTrustedDirectory("combining-bin")
        let argvLog = root.appending(path: "combining-argv.txt")
        let envLog = root.appending(path: "combining-env.txt")
        let recorder = try writeTrustedBinary("""
        #!/bin/sh
        : > '\(argvLog.path)'
        for a in "$@"; do printf '[%s]\\n' "$a" >> '\(argvLog.path)'; done
        printf 'XDG_CONFIG_HOME=%s\\n' "$XDG_CONFIG_HOME" > '\(envLog.path)'
        """, in: binDir)
        let cfgDir = try makeTrustedDirectory("cfg'\u{0301};echo BAD;").resolvingSymlinksInPath()
        let rootPath = root.path
        let account = UUID(uuidString: "12345678-9abc-def0-1234-56789abcdef0")!
        let connection = try ValidatedJackinConnection.validate(
            JackinConnectionSettings(binaryPath: recorder.path, configDirectory: cfgDir.path)
        ).get()
        let scripts = ProcessTerminalScripts(
            trust: FileTrust(ownerUID: getuid(), groups: [0, 80, getgid()]),
            systemDirectories: [],
            environment: { ["HOME": rootPath, "PATH": ""] }
        )
        let injectedPayloads = [
            "x'\u{0301}; printf INJECTED; #",
            "x'\u{FE0F}; printf INJECTED; #",
            "x'\u{200D}; printf INJECTED; #",
            "x'\u{20E3}; printf INJECTED; #",
        ]
        for (index, payload) in injectedPayloads.enumerated() {
            let script = try scripts.script(for: .rename(account: account, label: payload), using: connection)
            let scriptURL = root.appending(path: "run-\(index).command", directoryHint: .notDirectory)
            try Data(script.contents.utf8).write(to: scriptURL)
            let process = Process()
            let stdoutPipe = Pipe()
            process.executableURL = URL(fileURLWithPath: "/bin/sh")
            process.arguments = [scriptURL.path]
            process.currentDirectoryURL = root
            process.environment = ["PATH": "/bin:/usr/bin"]
            process.standardOutput = stdoutPipe
            try process.run()
            process.waitUntilExit()
            let stdoutText = String(decoding: stdoutPipe.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
            XCTAssertEqual(process.terminationStatus, 0, payload)
            XCTAssertFalse(stdoutText.contains("INJECTED"), "Shell injection via \(payload.debugDescription): \(stdoutText)")
            XCTAssertFalse(stdoutText.contains("BAD"), "Shell injection via XDG dir: \(stdoutText)")
            let argvLines = try String(contentsOf: argvLog, encoding: .utf8)
                .split(whereSeparator: \.isNewline)
                .map(String.init)
            XCTAssertEqual(argvLines, ["[account]", "[usage]", "[rename]", "[\(account.uuidString.lowercased())]", "[--]", "[\(payload)]"])
            let envText = try String(contentsOf: envLog, encoding: .utf8)
            XCTAssertEqual(envText.trimmingCharacters(in: .whitespacesAndNewlines), "XDG_CONFIG_HOME=\(cfgDir.path)")
        }
    }

    func testProcessTerminalScriptsQuotesXdgConfigHomeAndUsesLoginProbeFallback() async throws {
        let trust = FileTrust(ownerUID: getuid(), groups: [0, 80, getgid()])
        let binDir = try makeTrustedDirectory("bin")
        let envLog = root.appending(path: "child-env.txt")
        let jackin = try writeTrustedBinary("""
        #!/bin/sh
        if [ "$1" = "--version" ]; then echo "jackin 1.0.0"; exit 0; fi
        printf 'XDG_CONFIG_HOME=%s\\nXDG_CACHE_HOME=%s\\n' "$XDG_CONFIG_HOME" "$XDG_CACHE_HOME" > '\(envLog.path)'
        """, in: binDir)
        let shellDir = try makeTrustedDirectory("shell")
        let probedCfg = try makeTrustedDirectory("probed cfg").resolvingSymlinksInPath()
        let probedCache = try makeTrustedDirectory("probed cache").resolvingSymlinksInPath()
        let shellScript = try writeTrustedBinary("""
        #!/bin/sh
        echo "xdg_config=\(probedCfg.path)"
        echo "xdg_cache=\(probedCache.path)"
        echo "jackin_probe=end"
        """, in: shellDir, name: "sh")

        let rootPath = root.path
        let locator = JackinLocator(trust: trust, systemDirectories: [])
        let probeEnv = ["HOME": rootPath, "PATH": binDir.path, "SHELL": shellScript.path]
        let located = try await locator.locate(using: .automatic, baseEnvironment: probeEnv).get()
        XCTAssertEqual(located.executablePath, jackin.path)

        let probedScripts = ProcessTerminalScripts(
            trust: trust,
            locator: locator,
            systemDirectories: [],
            environment: { ["HOME": rootPath, "PATH": binDir.path] }
        )
        let automaticScript = try probedScripts.script(for: .remove(account: account), using: .automatic)
        let expectedProbedPrefix = "XDG_CONFIG_HOME='\(probedCfg.path)' XDG_CACHE_HOME='\(probedCache.path)' "
        XCTAssertEqual(automaticScript.displayCommand, "\(expectedProbedPrefix)'\(jackin.path)' account usage rm \(account.uuidString.lowercased())")
        XCTAssertTrue(automaticScript.contents.contains("\(expectedProbedPrefix)exec '\(jackin.path)'"))

        let overrideCfg = try makeTrustedDirectory("it's override cfg").resolvingSymlinksInPath()
        let partialConnection = try ValidatedJackinConnection.validate(
            JackinConnectionSettings(configDirectory: overrideCfg.path),
            trust: trust
        ).get()
        let actionRunner = makeLiveRunner(scripts: probedScripts) { .success(partialConnection) }
        try await actionRunner.run(.remove(providerID: cardID))
        let scriptURL = try XCTUnwrap(opened.first)
        let status = try runShellScript(scriptURL, in: root, environment: ["PATH": "/bin:/usr/bin"])
        XCTAssertEqual(status, 0)
        let envText = try String(contentsOf: envLog, encoding: .utf8)
        XCTAssertTrue(envText.contains("XDG_CONFIG_HOME=\(overrideCfg.path)\n"), envText)
        XCTAssertTrue(envText.contains("XDG_CACHE_HOME=\(probedCache.path)\n"), envText)

        let relativeFallbackScripts = ProcessTerminalScripts(
            trust: trust,
            locator: locator,
            systemDirectories: [],
            environment: { ["HOME": rootPath, "PATH": binDir.path, "XDG_CONFIG_HOME": "relative/cfg"] }
        )
        let relativeFallbackScript = try relativeFallbackScripts.script(for: .remove(account: account), using: .automatic)
        XCTAssertTrue(relativeFallbackScript.displayCommand.hasPrefix(expectedProbedPrefix), relativeFallbackScript.displayCommand)

        let directEnvScripts = ProcessTerminalScripts(
            trust: trust,
            systemDirectories: [],
            environment: { ["HOME": rootPath, "PATH": binDir.path, "XDG_CONFIG_HOME": "  \(overrideCfg.path)  "] }
        )
        let directScript = try directEnvScripts.script(for: .remove(account: account), using: .automatic)
        XCTAssertTrue(directScript.displayCommand.hasPrefix("XDG_CONFIG_HOME='\(overrideCfg.path.replacingOccurrences(of: "'", with: "'\\''"))' "))

        for overriddenEnv in ["relative/bad\ncfg", "/abs/bad\ncfg"] {
            let overriddenInvalidEnvScripts = ProcessTerminalScripts(
                trust: trust,
                locator: locator,
                systemDirectories: [],
                environment: { ["HOME": rootPath, "PATH": binDir.path, "XDG_CONFIG_HOME": overriddenEnv] }
            )
            let overriddenScript = try overriddenInvalidEnvScripts.script(for: .remove(account: account), using: partialConnection)
            XCTAssertTrue(
                overriddenScript.displayCommand.hasPrefix(
                    "XDG_CONFIG_HOME='\(overrideCfg.path.replacingOccurrences(of: "'", with: "'\\''"))' XDG_CACHE_HOME='\(probedCache.path)' "
                ),
                overriddenScript.displayCommand
            )
        }

        let cleanScripts = ProcessTerminalScripts(
            trust: trust,
            systemDirectories: [],
            environment: { ["HOME": rootPath, "PATH": binDir.path] }
        )
        let cleanScript = try cleanScripts.script(for: .remove(account: account), using: .automatic)
        XCTAssertFalse(cleanScript.displayCommand.contains("XDG_CONFIG_HOME="))
        XCTAssertFalse(cleanScript.displayCommand.contains("XDG_CACHE_HOME="))
        XCTAssertFalse(cleanScript.contents.contains("XDG_CONFIG_HOME="))
        XCTAssertFalse(cleanScript.contents.contains("XDG_CACHE_HOME="))
    }

    func testProcessTerminalScriptsResolvesTrustedBinaryAndRejectsUntrustedOrMissing() async throws {
        let trust = FileTrust(ownerUID: getuid(), groups: [0, 80, getgid()])
        let homeDir = try makeTrustedDirectory("home")
        let localBin = homeDir.appending(path: ".local/bin", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: localBin.deletingLastPathComponent(), withIntermediateDirectories: true)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: localBin.deletingLastPathComponent().path)
        try FileManager.default.createDirectory(at: localBin, withIntermediateDirectories: true)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: localBin.path)

        let localMarker = root.appending(path: "untrusted-local-ran")
        let localJackin = try writeTrustedBinary("#!/bin/sh\ntouch '\(localMarker.path)'\n", in: localBin)
        let scripts = ProcessTerminalScripts(
            trust: trust,
            systemDirectories: [],
            environment: { ["HOME": homeDir.path, "PATH": ""] }
        )
        let foundLocal = try scripts.script(for: .connect(provider: "claude"), using: .automatic)
        XCTAssertTrue(foundLocal.displayCommand.hasPrefix("'\(localJackin.path)' "))

        let pathBin = try makeTrustedDirectory("path-bin")
        let pathJackin = try writeTrustedBinary("#!/bin/sh\nexit 0\n", in: pathBin)
        try FileManager.default.setAttributes([.posixPermissions: 0o775], ofItemAtPath: localJackin.path)
        let pathFallbackScripts = ProcessTerminalScripts(
            trust: trust,
            systemDirectories: [],
            environment: { ["HOME": homeDir.path, "PATH": pathBin.path] }
        )
        let skippedUntrusted = try pathFallbackScripts.script(for: .connect(provider: "claude"), using: .automatic)
        XCTAssertTrue(skippedUntrusted.displayCommand.hasPrefix("'\(pathJackin.path)' "))
        XCTAssertFalse(FileManager.default.fileExists(atPath: localMarker.path))

        XCTAssertThrowsError(try scripts.script(for: .connect(provider: "claude"), using: .automatic)) { error in
            guard case .script(let message) = error as? TerminalActionFailure else { return XCTFail("\(error)") }
            XCTAssertTrue(message.contains("must be owned by you or root"), message)
        }
        XCTAssertFalse(FileManager.default.fileExists(atPath: localMarker.path))

        try FileManager.default.removeItem(at: localJackin)
        XCTAssertThrowsError(try scripts.script(for: .connect(provider: "claude"), using: .automatic)) { error in
            XCTAssertEqual(error as? TerminalActionFailure, .notInstalled)
        }

        let explicitConnection = try ValidatedJackinConnection.validate(
            JackinConnectionSettings(binaryPath: pathJackin.path),
            trust: trust
        ).get()
        let explicitBeatsLocal = try writeTrustedBinary("#!/bin/sh\nexit 0\n", in: localBin)
        XCTAssertNotEqual(explicitBeatsLocal.path, pathJackin.path)
        let explicitScript = try scripts.script(for: .connect(provider: "claude"), using: explicitConnection)
        XCTAssertTrue(explicitScript.displayCommand.hasPrefix("'\(pathJackin.path)' "))

        try FileManager.default.setAttributes([.posixPermissions: 0o775], ofItemAtPath: pathJackin.path)
        XCTAssertThrowsError(try scripts.script(for: .connect(provider: "claude"), using: explicitConnection)) { error in
            guard case .script = error as? TerminalActionFailure else { return XCTFail("\(error)") }
        }
        try FileManager.default.removeItem(at: pathJackin)
        XCTAssertThrowsError(try scripts.script(for: .connect(provider: "claude"), using: explicitConnection)) { error in
            guard case .script = error as? TerminalActionFailure else { return XCTFail("\(error)") }
        }

        let brokenAndWorkingLocator = JackinLocator(trust: trust, systemDirectories: [])
        let brokenHome = try makeTrustedDirectory("broken-home")
        let brokenLocalBin = brokenHome.appending(path: ".local/bin", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: brokenLocalBin.deletingLastPathComponent(), withIntermediateDirectories: true)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: brokenLocalBin.deletingLastPathComponent().path)
        try FileManager.default.createDirectory(at: brokenLocalBin, withIntermediateDirectories: true)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: brokenLocalBin.path)
        _ = try writeTrustedBinary("#!/bin/sh\nexit 1\n", in: brokenLocalBin)
        let workingBin = try makeTrustedDirectory("working-bin")
        let workingJackin = try writeTrustedBinary("#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"jackin 1.0.0\"; exit 0; fi\n", in: workingBin)
        let workingLocated = try await brokenAndWorkingLocator.locate(
            using: .automatic,
            baseEnvironment: ["HOME": brokenHome.path, "PATH": workingBin.path, "SHELL": "/nonexistent"]
        ).get()
        XCTAssertEqual(workingLocated.executablePath, workingJackin.path)
        let preferredScripts = ProcessTerminalScripts(
            trust: trust,
            locator: brokenAndWorkingLocator,
            systemDirectories: [],
            environment: { ["HOME": brokenHome.path, "PATH": workingBin.path] }
        )
        let preferredCommand = try preferredScripts.script(for: .connect(provider: "claude"), using: .automatic)
        XCTAssertTrue(preferredCommand.displayCommand.hasPrefix("'\(workingJackin.path)' "), preferredCommand.displayCommand)

        let shellOnlyBin = try makeTrustedDirectory("shell-only-bin")
        let shellOnlyJackin = try writeTrustedBinary("#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"jackin 1.0.0\"; exit 0; fi\n", in: shellOnlyBin)
        let shellDir = try makeTrustedDirectory("probe-shell")
        let probeShell = try writeTrustedBinary("""
        #!/bin/sh
        echo "jackin_path=\(shellOnlyJackin.path)"
        echo "jackin_probe=end"
        """, in: shellDir, name: "sh")
        let rootPath = root.path
        let locator = JackinLocator(trust: trust, systemDirectories: [])
        _ = try await locator.locate(using: .automatic, baseEnvironment: ["HOME": rootPath, "PATH": "", "SHELL": probeShell.path]).get()

        let cachedScripts = ProcessTerminalScripts(
            trust: trust,
            locator: locator,
            systemDirectories: [],
            environment: { ["HOME": rootPath, "PATH": ""] }
        )
        let fromCache = try cachedScripts.script(for: .connect(provider: "claude"), using: .automatic)
        XCTAssertTrue(fromCache.displayCommand.hasPrefix("'\(shellOnlyJackin.path)' "))

        let coldLocator = JackinLocator(trust: trust, systemDirectories: [])
        let coldScripts = ProcessTerminalScripts(
            trust: trust,
            locator: coldLocator,
            systemDirectories: [],
            environment: { ["HOME": rootPath, "PATH": "", "SHELL": probeShell.path] }
        )
        let coldRunner = makeLiveRunner(scripts: coldScripts) { .success(.automatic) }
        try await coldRunner.run(.connect(.claude))
        let coldOpened = try XCTUnwrap(opened.last)
        XCTAssertTrue(try String(contentsOf: coldOpened, encoding: .utf8).contains("exec '\(shellOnlyJackin.path)' "))

        try FileManager.default.setAttributes([.posixPermissions: 0o775], ofItemAtPath: shellOnlyJackin.path)
        XCTAssertThrowsError(try cachedScripts.script(for: .connect(provider: "claude"), using: .automatic)) { error in
            guard case .script = error as? TerminalActionFailure else { return XCTFail("\(error)") }
        }
        try FileManager.default.removeItem(at: shellOnlyJackin)
        _ = await locator.locate(using: .automatic, baseEnvironment: ["HOME": rootPath, "PATH": "", "SHELL": "/nonexistent"])
        XCTAssertNil(locator.cachedLocation().binaryPath)
        XCTAssertThrowsError(try cachedScripts.script(for: .connect(provider: "claude"), using: .automatic)) { error in
            XCTAssertEqual(error as? TerminalActionFailure, .notInstalled)
        }
    }

    func testAppDelegateWiresLiveTerminalScripts() throws {
        let pasteboard = NSPasteboard.withUniqueName()
        addTeardownBlock { pasteboard.releaseGlobally() }
        let defaults = isolatedDefaults()

        let liveContainer = AppDelegate().makeContainer(defaults: defaults, pasteboard: pasteboard)
        XCTAssertTrue(liveContainer.terminalRunner.isAvailable)
        XCTAssertTrue(liveContainer.popover.terminalRunner === liveContainer.terminalRunner)

        let binDir = try makeTrustedDirectory("app-delegate-bin")
        let jackin = try writeTrustedBinary("#!/bin/sh\nexit 0\n", in: binDir)
        try liveContainer.jackin.commitBinaryPath(jackin.path)
        try liveContainer.terminalRunner.copyCommand(for: .connect(.claude))
        XCTAssertEqual(pasteboard.string(forType: .string), "'\(jackin.path)' account usage connect -- 'claude'")

        let inertContainer = AppDelegate(makeSource: { EmptyUsageSource() }).makeContainer(defaults: isolatedDefaults(), pasteboard: pasteboard)
        XCTAssertFalse(inertContainer.terminalRunner.isAvailable)
        XCTAssertThrowsError(try inertContainer.terminalRunner.copyCommand(for: .connect(.claude))) { error in
            XCTAssertEqual(error as? TerminalActionFailure, .notInstalled)
        }
    }
}

@MainActor
final class DashboardTerminalFailureTests: QuietWindowTestCase {
    private var root: URL!

    override func setUp() async throws {
        try await super.setUp()
        root = FileManager.default.temporaryDirectory.appending(path: "jackin-dashboard-tests-\(UUID().uuidString)", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: root.path)
    }

    override func tearDown() async throws {
        HoverPopoverState.dismissAll()
        ReducedMotionPopoverController.dismissAll()
        try? FileManager.default.removeItem(at: root)
        try await super.tearDown()
    }

    func testRedeemAndFixFailuresSurfaceThroughPopoverStateAndClearOnReset() async throws {
        useAccessibilityTree()
        let account = Account(kind: .claude, label: "alice@example.com")
        let accountID = account.id
        let accountDir = root.appending(path: "alice@example.com", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: accountDir, withIntermediateDirectories: true)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: accountDir.path)

        let expiry = Date().addingTimeInterval(86_400)
        let jackin = accountDir.appending(path: "jackin", directoryHint: .notDirectory)
        try Data("#!/bin/sh\nexit 0\n".utf8).write(to: jackin)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: jackin.path)
        let resolvedJackin = jackin.resolvingSymlinksInPath()

        let rootPath = root.path
        let trust = FileTrust(ownerUID: getuid(), groups: [0, 80, getgid()])
        let source = StubUsageSource(
            accountList: [account],
            descriptorsByAccount: { [$0.provider.rateLimitResets] },
            snapshotForAccount: { item in
                .success(ProviderSnapshot(
                    providerID: item.cardID,
                    displayName: "Claude",
                    plan: "Max",
                    lines: [.values(label: "Rate Limit Resets", values: [MetricValue(number: 1, kind: .count, label: "available")], expiriesAt: [expiry])]
                ))
            }
        )
        let detailsSource = StubDetails { id in
            JackinDetailsInput(
                account: id,
                lines: [],
                resets: [
                    ResetGrantInput(
                        number: 1,
                        kind: "weekly",
                        expiresAt: expiry,
                        usable: true,
                        remaining: 1,
                        clears: [],
                        givesBackWeekly: false
                    )
                ]
            )
        }
        let scripts = ProcessTerminalScripts(
            trust: trust,
            systemDirectories: [],
            environment: { ["HOME": rootPath, "PATH": ""] }
        )
        let defaults = isolatedDefaults()
        let container = AppContainer(
            source: source,
            scripts: scripts,
            detailsSource: detailsSource,
            defaults: defaults
        )
        try container.jackin.commitBinaryPath(resolvedJackin.path)

        var openedScripts: [URL] = []
        let actionsDir = root.appending(path: "actions", directoryHint: .isDirectory)
        let nonLaunchingRunner = TerminalActionRunner(
            scripts: scripts,
            connection: { container.jackin.validated },
            accountID: { [weak container] cardID in container?.account(cardID: cardID)?.id },
            environment: TerminalActionRunner.Environment(
                directory: actionsDir,
                open: { url in openedScripts.append(url) },
                copy: { _ in },
                now: Date.init
            )
        )
        container.popover.terminalRunner = nonLaunchingRunner

        await container.refreshNow()
        container.dataStore.accountHealth[account.cardID] = AccountHealth(
            providerID: account.cardID,
            outcome: .failed(message: "Session expired", recovery: .reconnect, retryAt: nil),
            acquisition: .polledApi
        )
        XCTAssertEqual(container.accounts.map(\.id), [accountID])
        await container.details.load(accountID)
        XCTAssertEqual(container.details.resets(for: accountID).map(\.number), [1])

        container.hideFromScreenShare.isEnabled = true
        container.popover.dashboardTab = .allUsage
        let contentView = DashboardContentView(reorderLift: .constant(nil), scrollPosition: .constant(ScrollPosition(edge: .top)))
            .frame(width: PanelMetrics.width)
            .environment(\.accountConcealment, container.dataStore.concealment)
            .jackinUsageEnvironment(container)
            .animationReduction(true)
        let (_, host) = show(contentView, in: .titled, size: CGSize(width: PanelMetrics.width, height: 320))

        func allLabels(in rootNode: Any) -> [String] {
            accessibilityNodes(in: rootNode).compactMap { node in
                node.value(forKey: "accessibilityValue") as? String
                    ?? node.value(forKey: "accessibilityLabel") as? String
            }
        }

        try FileManager.default.setAttributes([.posixPermissions: 0o775], ofItemAtPath: resolvedJackin.path)

        try await waitUntil {
            accessibilityNodes(in: host).contains {
                ($0.value(forKey: "accessibilityHelp") as? String) == "Show details"
            }
        }
        let trigger = try XCTUnwrap(accessibilityNodes(in: host).first {
            ($0.value(forKey: "accessibilityHelp") as? String) == "Show details"
        })
        let existingWindows = Set(NSApp.windows.filter(\.isVisible).map(ObjectIdentifier.init))
        XCTAssertEqual((trigger as AnyObject).accessibilityPerformPress?(), true)
        try await waitUntil {
            NSApp.windows.contains { $0.isVisible && !existingWindows.contains(ObjectIdentifier($0)) }
        }
        let detailWindow = try XCTUnwrap(NSApp.windows.first {
            $0.isVisible && !existingWindows.contains(ObjectIdentifier($0))
        })
        let detailView = try XCTUnwrap(detailWindow.contentViewController?.view)
        func redeemAction() -> (node: NSObject, action: NSAccessibilityCustomAction)? {
            for node in accessibilityNodes(in: detailView) {
                guard let actions = node.value(forKey: "accessibilityCustomActions") as? [NSAccessibilityCustomAction],
                      let match = actions.first(where: { $0.name == "Redeem in Terminal" }) else { continue }
                return (node, match)
            }
            return nil
        }
        try await waitUntil { redeemAction() != nil }
        let matched = try XCTUnwrap(redeemAction())
        if let handler = matched.action.handler {
            XCTAssertTrue(handler())
        } else if let target = matched.action.target, let selector = matched.action.selector {
            _ = (target as AnyObject).perform(selector, with: matched.action)
        } else {
            XCTFail("Expected Redeem in Terminal action to have handler or target/selector")
        }
        try await waitUntil { container.popover.terminalFailure != nil }

        let redeemFailure = try XCTUnwrap(container.popover.terminalFailure)
        XCTAssertTrue(redeemFailure.contains("alice@example.com"))
        try await waitUntil {
            allLabels(in: host).contains { $0.contains("must be owned by you or root") && $0.contains(AccountConcealment.mask) }
        }
        XCTAssertFalse(allLabels(in: host).contains { $0.contains("alice@example.com") })

        container.popover.reset()
        XCTAssertNil(container.popover.terminalFailure)

        container.popover.dashboardTab = .priority
        try await waitUntil {
            accessibilityNodes(in: host).contains {
                ($0.value(forKey: "accessibilityLabel") as? String) == "Fix"
                    && ($0.value(forKey: "accessibilityRole") as? String) == NSAccessibility.Role.button.rawValue
            }
        }
        let fixButton = try XCTUnwrap(accessibilityNodes(in: host).first {
            ($0.value(forKey: "accessibilityLabel") as? String) == "Fix"
                && ($0.value(forKey: "accessibilityRole") as? String) == NSAccessibility.Role.button.rawValue
        })
        XCTAssertEqual((fixButton as AnyObject).accessibilityPerformPress?(), true)
        try await waitUntil { container.popover.terminalFailure != nil }
        try await waitUntil {
            allLabels(in: host).contains { $0.contains("must be owned by you or root") && $0.contains(AccountConcealment.mask) }
        }

        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: resolvedJackin.path)
        XCTAssertEqual((fixButton as AnyObject).accessibilityPerformPress?(), true)
        try await waitUntil { openedScripts.count == 1 }
        XCTAssertNil(container.popover.terminalFailure)

        let fakeHome = "/Users/secretuser"
        let homeLeakMessage = "\(fakeHome)/.local/bin/jackin must be owned by you or root"
        let scrubbedHome = container.dataStore.concealed.actionFailure(
            homeLeakMessage,
            home: fakeHome,
            identity: UserIdentity(shortName: "secretuser", fullName: "Secret User")
        )
        XCTAssertEqual(scrubbedHome, "~/.local/bin/jackin must be owned by you or root")
        let userLeak = container.dataStore.concealed.actionFailure(
            "secretuser could not open /Users/other/jackin",
            home: fakeHome,
            identity: UserIdentity(shortName: "secretuser", fullName: "Secret User")
        )
        XCTAssertEqual(userLeak, "\(AccountConcealment.mask) could not open /Users/\(AccountConcealment.mask)/jackin")
    }

    func testInFlightTerminalFailureIsDiscardedAfterPopoverReset() async throws {
        let binDir = root.appending(path: "bin", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: binDir, withIntermediateDirectories: true)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: binDir.path)
        let jackin = binDir.appending(path: "jackin", directoryHint: .notDirectory)
        try Data("#!/bin/sh\nexit 0\n".utf8).write(to: jackin)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: jackin.path)

        let rootPath = root.path
        let trust = FileTrust(ownerUID: getuid(), groups: [0, 80, getgid()])
        let scripts = ProcessTerminalScripts(
            trust: trust,
            systemDirectories: [],
            environment: { ["HOME": rootPath, "PATH": ""] }
        )
        let actionsDir = root.appending(path: "actions", directoryHint: .isDirectory)
        struct SuspendedOpenError: Error {}
        var resumeOpen: CheckedContinuation<Void, Error>?
        let popover = PopoverState()
        let validated = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: jackin.path)).get()
        let runner = TerminalActionRunner(
            scripts: scripts,
            connection: { .success(validated) },
            accountID: { _ in nil },
            environment: TerminalActionRunner.Environment(
                directory: actionsDir,
                open: { _ in
                    try await withCheckedThrowingContinuation { continuation in
                        resumeOpen = continuation
                    }
                },
                copy: { _ in },
                now: Date.init
            )
        )
        popover.terminalRunner = runner
        popover.startTerminalAction(.connect(.claude))
        try await waitUntil { resumeOpen != nil }
        popover.reset()
        resumeOpen?.resume(throwing: SuspendedOpenError())
        try await Task.sleep(for: .milliseconds(50))
        XCTAssertNil(popover.terminalFailure)
    }
}
