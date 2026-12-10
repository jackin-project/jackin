// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import XCTest
@testable import JackinUsage

final class JackinSettingsTextsTests: XCTestCase {
    private let mask = AccountConcealment.mask
    private let home = "/Users/bob"

    private func texts(_ concealment: AccountConcealment, labels: [String] = [], home: String? = nil) -> JackinSettingsTexts {
        JackinSettingsTexts(scrubber: concealment.scrubber(labels: labels), home: home ?? self.home)
    }

    func testTheHomeDirectoryCollapsesToATildeAndOtherUsersFoldersAreMasked() {
        XCTAssertEqual(HomeDirectoryMask.masked("/Users/bob/bin/jackin", home: home), "~/bin/jackin")
        XCTAssertEqual(HomeDirectoryMask.masked("/Users/bob", home: home), "~")
        XCTAssertEqual(HomeDirectoryMask.masked("/Users/alice/bin/jackin", home: home), "/Users/\(mask)/bin/jackin")
        XCTAssertEqual(HomeDirectoryMask.masked("/Users/bobby/bin", home: home), "/Users/\(mask)/bin")
        XCTAssertEqual(HomeDirectoryMask.masked("/Users/alice must be owned by you", home: home), "/Users/\(mask) must be owned by you")
        XCTAssertEqual(HomeDirectoryMask.masked("XDG_CONFIG_HOME=/Users/bob/.config (/Users/bob/x), /Users/carol/y", home: home), "XDG_CONFIG_HOME=~/.config (~/x), /Users/\(mask)/y")
        XCTAssertEqual(HomeDirectoryMask.masked("/Users/Jane Doe/bin/jackin", home: "/Users/Jane Doe"), "~/bin/jackin")
        XCTAssertEqual(HomeDirectoryMask.masked("/var/root/bin and /Users/bob", home: "/var/root"), "~/bin and /Users/\(mask)")
    }

    func testOtherPathsAndWordsStayAsTheyAre() {
        for text in ["/opt/homebrew/bin/jackin", "/Users/", "/Users//x", "x/Users/bob", "Users/bob/x", "no path here", ""] {
            XCTAssertEqual(HomeDirectoryMask.masked(text, home: home), text, text)
        }
        XCTAssertEqual(HomeDirectoryMask.masked("/Users/bob/x", home: "/"), "/Users/\(mask)/x", "the root is never a home folder")
    }

    func testEveryJackinSettingsTextHidesTheHomeFolderAndTheAccountNamesWhilePrivacyModeIsOn() {
        let on = texts(.accounts, labels: ["Quillfeather"])
        let binary = "/Users/bob/Quillfeather/jackin"
        let failure = JackinConnectionFailure.binaryNotTrusted(at: binary).message
        XCTAssertEqual(on.binary(binary), "~/\(mask)/jackin")
        XCTAssertNil(on.binary(nil))
        XCTAssertEqual(on.configDirectory(draft: "/Users/alice/Quillfeather", saved: "/Users/bob/.config"), "/Users/\(mask)/\(mask)")
        XCTAssertEqual(on.configDirectory(draft: nil, saved: "/Users/bob/.config"), "~/.config")
        XCTAssertEqual(on.configDirectory(draft: nil, saved: nil), "")
        let visible = on.failure(failure)
        XCTAssertEqual(visible, "~/\(mask)/jackin must be owned by you or root and must not be writable by other users.")
        XCTAssertEqual(on.failure("jackin failed in /Users/bob/work, see /Users/alice/log"), "jackin failed in ~/work, see /Users/\(mask)/log")
    }

    func testNothingIsHiddenWhilePrivacyModeIsOff() {
        let off = texts(.off, labels: ["Quillfeather"])
        let binary = "/Users/bob/Quillfeather/jackin"
        XCTAssertEqual(off.binary(binary), binary)
        XCTAssertEqual(off.configDirectory(draft: nil, saved: "/Users/alice/x"), "/Users/alice/x")
        XCTAssertEqual(off.failure(JackinConnectionFailure.binaryNotTrusted(at: binary).message), JackinConnectionFailure.binaryNotTrusted(at: binary).message)
    }
}
