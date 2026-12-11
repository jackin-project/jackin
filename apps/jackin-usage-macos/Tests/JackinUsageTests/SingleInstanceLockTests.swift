// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import XCTest
@testable import JackinUsage

@MainActor
final class SingleInstanceLockTests: XCTestCase {
    func testSecondAcquisitionIsRejectedUntilTheFirstTokenIsReleased() throws {
        let lockURL = makeLockURL()
        var token: SingleInstanceLock.Token?

        switch SingleInstanceLock.acquire(at: lockURL) {
        case .acquired(let acquired):
            token = acquired
        default:
            XCTFail("first acquisition should own the lock")
        }

        XCTAssertNotNil(token)
        assertAlreadyRunning(SingleInstanceLock.acquire(at: lockURL))
        token = nil

        switch SingleInstanceLock.acquire(at: lockURL) {
        case .acquired:
            break
        default:
            XCTFail("lock should be acquirable after the first token is released")
        }
    }

    private func makeLockURL() -> URL {
        FileManager.default.temporaryDirectory
            .appendingPathComponent("jackinusage-lock-\(UUID().uuidString)", isDirectory: true)
            .appendingPathComponent("JackinUsage.lock")
    }

    private func assertAlreadyRunning(
        _ acquisition: SingleInstanceLock.Acquisition,
        file: StaticString = #filePath,
        line: UInt = #line
    ) {
        guard case .alreadyRunning = acquisition else {
            XCTFail("second acquisition should be rejected", file: file, line: line)
            return
        }
    }
}
