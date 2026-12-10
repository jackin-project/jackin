// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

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

        func script(for request: TerminalScriptRequest) throws(TerminalActionFailure) -> TerminalScript {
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

    private func files() -> [String] {
        ((try? FileManager.default.contentsOfDirectory(atPath: directory.path)) ?? []).sorted()
    }

    func testWritesTheScriptContentsPrivatelyAndOpensIt() async throws {
        let scripts = StubScripts()
        try await runner(scripts: scripts).run(.reconnect(providerID: cardID))

        XCTAssertEqual(files(), ["jackin-0f3a9c.command"])
        let url = directory.appending(path: "jackin-0f3a9c.command")
        XCTAssertEqual(try mode(url), 0o700, "an executable script only its owner can read or change")
        XCTAssertEqual(try mode(directory), 0o700)
        let expected = try scripts.script(for: .reconnect(account: account)).contents
        XCTAssertEqual(try String(contentsOf: url, encoding: .utf8), expected)
        XCTAssertTrue(expected.contains("rm -f -- \"$0\""))
        XCTAssertEqual(opened, [url])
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

    func testAFailedOpenDeletesTheFile() async throws {
        failsToOpen = true
        do {
            try await runner().run(.remove(providerID: cardID))
            XCTFail("expected the open to fail")
        } catch {
            guard case .open = error else { return XCTFail("\(error)") }
        }
        XCTAssertEqual(files(), [])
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

    func testRunningTwiceReplacesTheFileInsteadOfFailing() async throws {
        let runner = runner()
        try await runner.run(.connect(.claude))
        try await runner.run(.connect(.claude))

        XCTAssertEqual(files(), ["jackin-0f3a9c.command"])
        XCTAssertEqual(opened.count, 2)
    }

    func testSweepRemovesOnlyStaleCommandFiles() throws {
        try FileManager.default.createDirectory(
            at: directory, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700]
        )
        func put(_ name: String, age: TimeInterval) throws {
            let url = directory.appending(path: name)
            try "x".write(to: url, atomically: true, encoding: .utf8)
            try FileManager.default.setAttributes([.modificationDate: now.addingTimeInterval(-age)], ofItemAtPath: url.path)
        }
        try put("old.command", age: 2 * 3600)
        try put("fresh.command", age: 60)
        try put("notes.txt", age: 2 * 3600)

        runner().sweep()
        XCTAssertEqual(files(), ["fresh.command", "notes.txt"])
        runner().sweep()
        XCTAssertEqual(files(), ["fresh.command", "notes.txt"])
    }

    func testSweepLeavesAMissingDirectoryAlone() {
        runner().sweep()
        XCTAssertFalse(FileManager.default.fileExists(atPath: directory.path))
    }
}
