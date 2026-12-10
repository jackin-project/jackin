// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import XCTest
@testable import JackinUsage

final class JackinSettingsTextsTests: XCTestCase {
    private let mask = AccountConcealment.mask
    private let home = "/Users/bob"

    private let identity = UserIdentity(shortName: "bob", fullName: "Robert Jo Builder")

    private func texts(_ concealment: AccountConcealment, labels: [String] = [], home: String? = nil, identity: UserIdentity? = nil) -> JackinSettingsTexts {
        JackinSettingsTexts(scrubber: concealment.scrubber(labels: labels), home: home ?? self.home, identity: identity ?? self.identity)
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

    func testTheUsersFolderIsMaskedWhereverItAppearsAndTheHomeCollapsesUnlessAWordPrecedesIt() {
        let cases: [(String, String)] = [
            ("file:///Users/alice/x", "file:/Users/\(mask)/x"),
            ("file:///Users/bob/x", "file:~/x"),
            ("`/Users/alice/x`", "`/Users/\(mask)/x`"),
            ("`/Users/bob/x`", "`~/x`"),
            ("{/Users/alice}", "{/Users/\(mask)}"),
            ("{/Users/bob}", "{~}"),
            ("a|/Users/alice/x", "a|/Users/\(mask)/x"),
            ("a|/Users/bob/x", "a|~/x"),
            ("\\/Users/alice/x", "\\/Users/\(mask)/x"),
            ("\\/Users/bob/x", "\\~/x"),
            ("\u{200B}/Users/alice/x", "\u{200B}/Users/\(mask)/x"),
            ("\u{200B}/Users/bob/x", "\u{200B}~/x"),
            ("-I/Users/alice/inc", "-I/Users/\(mask)/inc"),
            ("-I/Users/bob/inc", "-I/Users/\(mask)/inc"),
            ("x/Users/bob", "x/Users/\(mask)"),
            ("/Volumes/X/Users/alice/x", "/Volumes/X/Users/\(mask)/x"),
            ("/Volumes/X/Users/bob/x", "/Volumes/X/Users/\(mask)/x"),
            ("/System/Volumes/Data/Users/alice/x", "/System/Volumes/Data/Users/\(mask)/x"),
            ("/System/Volumes/Data/Users/bob/x", "/System/Volumes/Data/Users/\(mask)/x"),
            ("//Users//alice//x", "/Users/\(mask)//x"),
            ("//Users//bob//x", "~//x"),
            ("/./Users/./alice/./x", "/Users/\(mask)/./x"),
            ("/./Users/./bob/./x", "~/./x"),
            ("/Users//x", "/Users/\(mask)"),
            ("/users/ALICE.q/x", "/users/\(mask)/x"),
            ("/USERS/BOB/x", "~/x"),
            ("/Users/bobby", "/Users/\(mask)"),
            ("/Users/bob\u{200B}x", "/Users/\(mask)"),
            ("/Users/alice\u{200B}x", "/Users/\(mask)"),
            ("/Users/al\u{200B}ice/x", "/Users/\(mask)/x"),
            ("/Users/ali\u{AD}ce/x", "/Users/\(mask)/x"),
            ("/Users/bob/../alice/x", "~/../\(mask)/x"),
            ("/Users/bob/x/../../alice/y", "~/x/../../\(mask)/y"),
            ("/Users/bob/./../alice/./x", "~/./../\(mask)/./x"),
            ("/Users/bob/../alice/../carol/x", "~/../\(mask)/../\(mask)/x"),
            ("/Users/alice/../carol/x", "/Users/\(mask)/../\(mask)/x"),
            ("/Users/bob/../../etc/alice", "~/../../etc/alice"),
            ("/Users/bob/x/../y", "~/x/../y"),
            ("/Users/bob/../Users/alice/x", "~/../Users/\(mask)/x"),
            ("/Users/bob/../alice and /Users/carol", "~/../\(mask) and /Users/\(mask)"),
            ("x\u{0301}/Users/bob/x", "x\u{0301}/Users/\(mask)/x"),
            ("\u{0301}/Users/bob/x", "\u{0301}~/x"),
            (" \u{0301}/Users/bob/x", " \u{0301}~/x"),
            ("/Users/Jane Doe/bin", "/Users/\(mask) Doe/bin"),
        ]
        for (text, expected) in cases {
            XCTAssertEqual(HomeDirectoryMask.masked(text, home: home), expected, text)
        }
        XCTAssertEqual(HomeDirectoryMask.masked("/var//root/./bin and /var/root", home: "/var/root"), "~/./bin and ~")
    }

    func testAMillionAdversarialScalarsAreCappedAndEveryUserNameInTheKeptPartIsMasked() {
        let unit = "/Users/alice/x "
        let inputs = [
            String(repeating: unit, count: 1_000_000 / unit.unicodeScalars.count),
            String(repeating: "/Users/", count: 150_000),
            String(repeating: "/Users/alice ", count: 80_000),
            String(repeating: "/Users/x ", count: 120_000),
            String(repeating: "/\u{0301}", count: 500_000),
        ]
        for input in inputs {
            let masked = HomeDirectoryMask.masked("/Users/bob/../alice " + input, home: home)
            XCTAssertTrue(masked.hasPrefix("~/../\(mask) "))
            XCTAssertFalse(masked.contains("alice"))
            XCTAssertTrue(masked.hasSuffix(ScrubbedText.ellipsis))
            XCTAssertEqual(texts(.accounts).failure(input).unicodeScalars.count, AccountScrubber.maxLength + 1)
        }
    }

    func testTheUserNameIsMaskedInAnyFormWhilePrivacyModeIsOn() {
        let on = texts(.accounts)
        XCTAssertEqual(on.failure("signed in as bob (Robert Builder)"), "signed in as \(mask) (\(mask) \(mask))")
        XCTAssertEqual(on.failure("Hello BOB, robert and Jo, builder."), "Hello \(mask), \(mask) and Jo, \(mask).")
        XCTAssertEqual(on.failure("bobby bob2 xbob"), "bobby bob2 xbob")
        XCTAssertEqual(on.failure("/Users/bob/Robert/x"), "~/\(mask)/x")
        XCTAssertEqual(on.failure("user=bob\u{0301}"), "user=\(mask)")
        XCTAssertEqual(on.failure("\u{0301}bob and \u{0301}Robert"), "\u{0301}\(mask) and \u{0301}\(mask)")
        let jane = UserIdentity(shortName: "bob", fullName: "Jane Doe")
        XCTAssertEqual(texts(.accounts, home: "/Users/Jane Doe", identity: jane).binary("/Users/Jane Doe/bin/jackin"), "~/bin/jackin")
        XCTAssertEqual(texts(.accounts, identity: jane).binary("/Users/Jane Doe/bin/jackin"), "/Users/\(mask) \(mask)/bin/jackin")
        XCTAssertEqual(texts(.off).failure("bob /Users/bob/x"), "bob /Users/bob/x")
        XCTAssertEqual(texts(.accounts, identity: UserIdentity(shortName: "", fullName: "")).failure("a b /x"), "a b /x")
        XCTAssertEqual(UserIdentity(shortName: "bob", fullName: "Robert Jo Builder").labels, ["bob", "Robert Jo Builder", "Robert", "Builder"])
    }

    func testOtherPathsAndWordsStayAsTheyAre() {
        for text in ["/opt/homebrew/bin/jackin", "/Users/", "Users/bob/x", "http://example.com/a//b/./c", "no path here", ""] {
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
