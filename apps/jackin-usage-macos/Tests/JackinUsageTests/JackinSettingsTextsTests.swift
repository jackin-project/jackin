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
        XCTAssertEqual(HomeDirectoryMask.masked("/Users/alice must be owned by you", home: home), "/Users/\(mask)")
        XCTAssertEqual(HomeDirectoryMask.masked("XDG_CONFIG_HOME=/Users/bob/.config (/Users/bob/x), /Users/carol/y", home: home), "XDG_CONFIG_HOME=~/.config (/Users/\(mask)/x), /Users/\(mask)/y")
        XCTAssertEqual(HomeDirectoryMask.masked("/Users/Jane Doe/bin/jackin", home: "/Users/Jane Doe"), "~/bin/jackin")
        XCTAssertEqual(HomeDirectoryMask.masked("/var/root/bin and /Users/bob", home: "/var/root"), "~/bin and /Users/\(mask)")
    }

    func testTheUsersFolderIsMaskedWhereverItAppearsAndTheHomeCollapsesUnlessAWordPrecedesIt() {
        let cases: [(String, String)] = [
            ("file:///Users/alice/x", "file:///Users/\(mask)/x"),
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
            ("//Users//alice//x", "//Users//\(mask)//x"),
            ("//Users//bob//x", "~//x"),
            ("/./Users/./alice/./x", "/./Users/./\(mask)/./x"),
            ("/./Users/./bob/./x", "~/./x"),
            ("/Users//x", "/Users//\(mask)"),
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
            ("/Users/bob/../Users/alice/x", "~/../\(mask)/\(mask)/x"),
            ("/Users/bob/../alice and /Users/carol", "~/../\(mask)/Users/\(mask)"),
            ("x\u{0301}/Users/bob/x", "x\u{0301}/Users/\(mask)/x"),
            ("\u{0301}/Users/bob/x", "\u{0301}~/x"),
            (" \u{0301}/Users/bob/x", " \u{0301}~/x"),
            ("/Users/Jane Doe/bin", "/Users/\(mask)/bin"),
            ("/u\u{17F}ers/alice/x", "/u\u{17F}ers/\(mask)/x"),
            ("/USERS/ALICE/x", "/USERS/\(mask)/x"),
            ("/u\u{17F}ers/BOB/x", "~/x"),
            ("/Users/bob/../u\u{17F}ers/alice", "~/../\(mask)/\(mask)"),
            ("../Users/bob/x", "../Users/\(mask)/x"),
            ("./Users/bob/x", "./Users/\(mask)/x"),
            ("../Users/alice/x", "../Users/\(mask)/x"),
            ("Users/alice/x", "Users/\(mask)/x"),
            ("Users/bob/x", "Users/\(mask)/x"),
            ("see Users/alice/x", "see Users/\(mask)/x"),
            ("/tmp/x Users/alice", "/tmp/x Users/\(mask)"),
            ("U\u{17F}ers/alice", "U\u{17F}ers/\(mask)"),
            ("Users/", "Users/"),
            ("Users x/alice", "Users x/alice"),
            ("x\u{200B}/Users/bob/x", "x\u{200B}/Users/\(mask)/x"),
            ("xUsers/alice", "xUsers/alice"),
            ("-Users/alice/x", "-Users/\(mask)/x"),
            ("\u{2026}Users/alice", "\u{2026}Users/\(mask)"),
            ("*Users/alice", "*Users/\(mask)"),
            ("\\Users/alice", "\\Users/\(mask)"),
            ("$Users/alice", "$Users/\(mask)"),
            ("@Users/alice", "@Users/\(mask)"),
            ("\u{200B}Users/alice", "\u{200B}Users/\(mask)"),
            ("Us\u{200B}ers/alice", "Us\u{200B}ers/\(mask)"),
            ("Users\u{0301}/alice", "Users\u{0301}/alice"),
            ("/tmp/x ~/../carol/x", "/tmp/x ~/../\(mask)/x"),
            ("/Users/bob/x ~/../alice/x", "~/x ~/../\(mask)/x"),
            ("~/x ~/../carol", "~/x ~/../\(mask)"),
        ]
        for (text, expected) in cases {
            XCTAssertEqual(HomeDirectoryMask.masked(text, home: home), expected, text)
        }
        XCTAssertEqual(HomeDirectoryMask.masked("/var//root/./bin and /var/root", home: "/var/root"), "~/./bin and /var/\(mask)")
    }

    func testPathComponentsMayHoldSpacesAndPunctuationAndOnlyTheResolvedPositionDecidesWhatIsMasked() {
        let cases: [(String, String)] = [
            ("/Users/bob/my docs/../../alice/config", "~/my docs/../../\(mask)/config"),
            ("/Users/bob/a(b)/../../alice", "~/a(b)/../../\(mask)"),
            ("/Users/bob/a,b/../../alice", "~/a,b/../../\(mask)"),
            ("/Users/bob/a\u{A0}b/../../alice", "~/a\u{A0}b/../../\(mask)"),
            ("Library/Application Support/../../../alice", "Library/Application Support/../../../alice"),
            ("../alice/x", "../alice/x"),
            ("/Users/bob/../Users/../alice", "~/../\(mask)/../\(mask)"),
            ("/Users/bob/../users/..//alice", "~/../\(mask)/..//\(mask)"),
            ("/Users/../Users/../alice", "/Users/../Users/../alice"),
            ("/Users/Jane Doe/bin", "/Users/\(mask)/bin"),
            ("/Users/Jane Doe/../Jo, Roe/x", "/Users/\(mask)/../\(mask), Roe/x"),
            ("/private/Users/alice/x", "/private/Users/\(mask)/x"),
            ("/Users/alice/../../../../alice", "/Users/\(mask)/../../../../alice"),
        ]
        for (text, expected) in cases {
            XCTAssertEqual(HomeDirectoryMask.masked(text, home: home), expected, text)
        }
        XCTAssertEqual(HomeDirectoryMask.masked("/home/zed/../alice", home: "/home/zed"), "~/../\(mask)")
        XCTAssertEqual(HomeDirectoryMask.masked("/home/zed/x and /home/alice/y", home: "/home/zed"), "~/x and /home/\(mask)/y")
        XCTAssertEqual(HomeDirectoryMask.masked("/home/zed/../zed/x", home: "/home/zed"), "~/x")
        XCTAssertEqual(HomeDirectoryMask.masked("/etc/hosts and /root/x", home: "/root"), "/etc/hosts and /root/x")
    }

    func testPathIdentityKeepsAccentsAndSpacingButFoldsCase() {
        let josé = "/Users/jos\u{E9}"
        XCTAssertEqual(HomeDirectoryMask.masked("/Users/jose/x", home: josé), "/Users/\(mask)/x")
        XCTAssertEqual(HomeDirectoryMask.masked("/Users/jos\u{E9}/x", home: josé), "~/x")
        XCTAssertEqual(HomeDirectoryMask.masked("/Users/JOSE\u{0301}/x", home: josé), "~/x")
        XCTAssertEqual(HomeDirectoryMask.masked("/Users/Jane  Doe/x", home: "/Users/Jane Doe"), "/Users/\(mask)/x")
        XCTAssertEqual(HomeDirectoryMask.masked("/Users/JANE DOE/x", home: "/Users/Jane Doe"), "~/x")
    }

    func testFloodsOfInvisibleScalarsAreMaskedWhole() {
        let count = 200_000
        let marks = String(repeating: "\u{0301}", count: count)
        let invisible = String(repeating: "\u{200B}", count: count)
        XCTAssertEqual(HomeDirectoryMask.masked("a" + marks + "/Users/bob/x", home: home), "a" + marks + "/Users/\(mask)/x")
        XCTAssertEqual(HomeDirectoryMask.masked("a" + marks, home: home), "a" + marks)
        XCTAssertEqual(HomeDirectoryMask.masked(" " + invisible + "~a", home: home), " " + invisible + "~\(mask)")
        XCTAssertEqual(HomeDirectoryMask.masked("/" + invisible, home: home), "/" + invisible)
        XCTAssertEqual(HomeDirectoryMask.masked(invisible + "/Users/bob/x", home: home), invisible + "~/x")
        XCTAssertEqual(HomeDirectoryMask.masked(String(repeating: "!", count: count) + "Users/alice", home: home), String(repeating: "!", count: count) + "Users/\(mask)")
        XCTAssertEqual(HomeDirectoryMask.masked("~" + marks + "3", home: home), "~\(mask)")
    }

    func testATildeIsTheHomeFolderAndATildeNameIsMasked() {
        let cases: [(String, String)] = [
            ("~", "~"),
            ("~ x", "~ x"),
            ("~/x", "~/x"),
            ("~/../alice", "~/../\(mask)"),
            ("~/../bob/x", "~/x"),
            ("~alice/x", "~\(mask)/x"),
            ("~alice/../carol", "~\(mask)/../\(mask)"),
            ("(~alice)", "(~\(mask))"),
            ("~alice, ~carol", "~\(mask), ~\(mask)"),
            ("a~b", "a~b"),
            ("a ~/x", "a ~/x"),
            ("/Users/bob/x ~carol/y", "~/x ~\(mask)/y"),
            ("/tmp/x ~carol", "/tmp/x ~\(mask)"),
            ("see ~/x and ~carol", "see ~/x and ~\(mask)"),
            ("Retry ~3 times", "Retry ~\(mask) times"),
            ("~10 min", "~\(mask) min"),
            ("~. x", "~\(mask) x"),
            ("file-~carol.txt", "file-~\(mask)"),
            ("~_svc/x", "~\(mask)/x"),
            ("~\u{E9}mile/x", "~\(mask)/x"),
            ("k=~carol,~dave;~erin:~fay", "k=~\(mask),~\(mask);~\(mask):~\(mask)"),
            ("\"~carol\" '~dave' [~erin]", "\"~\(mask)\" '~\(mask)' [~\(mask)]"),
            ("/tmp/~carol", "/tmp/~carol"),
            ("!~alice/x", "!~\(mask)/x"),
            (".~alice", ".~\(mask)"),
            ("\u{201C}~alice/x\u{201D}", "\u{201C}~\(mask)/x\u{201D}"),
            ("\u{2014}~alice", "\u{2014}~\(mask)"),
            ("x~alice", "x~alice"),
            ("~\u{200B}carol/x", "~\(mask)/x"),
            ("~\u{0301}carol/x", "~\(mask)/x"),
            ("~\u{00AD}carol/x", "~\(mask)/x"),
            ("~\u{200B}/../carol", "~\(mask)/../\(mask)"),
            ("~\u{200B}3 times", "~\(mask) times"),
            ("~1bob", "~\(mask)"),
            ("~9lives/x", "~\(mask)/x"),
            ("~.dot", "~\(mask)"),
            ("~+plus", "~\(mask)"),
            ("~$dollar", "~\(mask)"),
            ("!~1bob", "!~\(mask)"),
            ("~-dash/../carol", "~\(mask)/../\(mask)"),
            ("~\u{200B}/../bob/x", "~/x"),
        ]
        for (text, expected) in cases {
            XCTAssertEqual(HomeDirectoryMask.masked(text, home: home), expected, text)
        }
    }

    func testABareTildeIsTheHomeFolderOnlyAtAShellTildeBoundary() {
        let cases: [(String, String)] = [
            ("a-~/../bob/x", "a-~/../bob/x"),
            ("/tmp/a-~/../bob/x", "/tmp/a-~/../bob/x"),
            (",~/../bob/x", ",~/../bob/x"),
            ("!~/../bob/x", "!~/../bob/x"),
            ("x=~/../bob/x", "x=~/x"),
            ("PATH=/a:~/../bob/x", "PATH=/a:~/x"),
            ("(~/../bob/x)", "(~/x)"),
            ("[~/../bob/x]", "[~/x]"),
            ("\"~/../bob/x\"", "\"~/x\""),
            ("'~/../bob/x'", "'~/x'"),
            ("`~/../bob/x`", "`~/x`"),
            ("\u{201C}~/../bob/x\u{201D}", "\u{201C}~/x\u{201D}"),
            ("\u{200B}~/../bob/x", "\u{200B}~/x"),
            ("x\u{200B}-~/../bob/x", "x\u{200B}-~/../bob/x"),
            ("-\u{0301}~/../bob/x", "-\u{0301}~/../bob/x"),
            ("~/../bob/x", "~/x"),
            ("x;~/../bob/x", "x;~/x"),
            ("x;~/../alice/x", "x;~/../\(mask)/x"),
            ("x|~/../alice/x", "x|~/../\(mask)/x"),
            ("x&~/../alice/x", "x&~/../\(mask)/x"),
            ("x>~/../alice/x", "x>~/../\(mask)/x"),
        ]
        for (text, expected) in cases {
            XCTAssertEqual(HomeDirectoryMask.masked(text, home: home), expected, text)
        }
    }

    func testAHomeFolderIsAUsersRootLikeUsersForAnyHome() {
        for home in ["/Users/bob", "/var/root", "/home/zed"] {
            XCTAssertEqual(HomeDirectoryMask.masked("/home/alice/x", home: home), "/home/\(mask)/x", home)
            XCTAssertEqual(HomeDirectoryMask.masked("/HOME/alice", home: home), "/HOME/\(mask)", home)
            XCTAssertEqual(HomeDirectoryMask.masked("/srv/home/alice/x", home: home), "/srv/home/\(mask)/x", home)
            XCTAssertEqual(HomeDirectoryMask.masked("~/../../home/alice", home: "/Users/bob"), "~/../../home/\(mask)")
        }
        XCTAssertEqual(HomeDirectoryMask.masked("/home/zed/x", home: "/home/zed"), "~/x")
    }

    func testARelativeHomeRootAndDefaultIgnorableScalarsInsideARootCannotHideAName() {
        let cases: [(String, String)] = [
            ("home/alice/x", "home/\(mask)/x"),
            ("Home/alice", "Home/\(mask)"),
            ("(home/alice", "(home/\(mask)"),
            ("Users/alice", "Users/\(mask)"),
            ("Users\u{FE0F}/alice", "Users\u{FE0F}/\(mask)"),
            ("Users\u{034F}/alice", "Users\u{034F}/\(mask)"),
            ("/Users\u{FE0F}/alice", "/Users\u{FE0F}/\(mask)"),
            ("/Users/bo\u{FE0F}b/x", "~/x"),
        ]
        for (text, expected) in cases {
            XCTAssertEqual(HomeDirectoryMask.masked(text, home: home), expected, text)
        }
    }

    func testInvisibleScalarsInsideUsersAndANameFollowingATildeInsideAComponentCannotHideAName() {
        let cases: [(String, String)] = [
            ("U\u{200B}\u{200B}sers/alice", "U\u{200B}\u{200B}sers/\(mask)"),
            ("Us\u{200B}\u{200B}\u{200B}ers/alice", "Us\u{200B}\u{200B}\u{200B}ers/\(mask)"),
            ("Us\u{00AD}\u{00AD}ers/alice", "Us\u{00AD}\u{00AD}ers/\(mask)"),
            ("/Users/alice~carol", "/Users/\(mask)"),
            ("/Users/alice~carol/x", "/Users/\(mask)/x"),
            ("/Users/bo\u{200B}b/x", "~/x"),
        ]
        for (text, expected) in cases {
            XCTAssertEqual(HomeDirectoryMask.masked(text, home: home), expected, text)
        }
        XCTAssertFalse(HomeDirectoryMask.masked("/Users/alice~carol/x", home: home).contains("carol"))
    }

    func testAPathRunEndsAtANewlineAClosingQuoteOrBracketBeforeWhitespaceOrAPunctuationMarkBeforeASpace() {
        let cases: [(String, String)] = [
            ("/Users/alice\n/Users/carol", "/Users/\(mask)\n/Users/\(mask)"),
            ("/Users/alice\r\n/Users/carol/x", "/Users/\(mask)\r\n/Users/\(mask)/x"),
            ("\"/Users/alice/a b\" and x", "\"/Users/\(mask)/a b\" and x"),
            ("(/Users/alice)", "(/Users/\(mask))"),
            ("[/Users/alice] x", "[/Users/\(mask)] x"),
            ("<file:///Users/alice/x>", "<file:///Users/\(mask)/x>"),
            ("'/Users/bob/x'", "'~/x'"),
            ("/Users/alice, /Users/carol", "/Users/\(mask), /Users/\(mask)"),
            ("/Users/alice; /Users/carol", "/Users/\(mask); /Users/\(mask)"),
            ("/Users/alice: not found", "/Users/\(mask): not found"),
            ("/Users/alice) rest", "/Users/\(mask)) rest"),
            ("/Users/alice:/Users/carol", "/Users/\(mask)/Users/\(mask)"),
            ("/Users/alice,x", "/Users/\(mask)"),
            ("/Users/alice' rest", "/Users/\(mask)' rest"),
            ("/Users/alice)x", "/Users/\(mask)"),
            ("/Users/a(b)", "/Users/\(mask)"),
            ("/Users/a(b) rest", "/Users/\(mask)"),
            ("/Users/alice/a(b)", "/Users/\(mask)/a(b)"),
            ("(/Users/a(b))", "(/Users/\(mask))"),
        ]
        for (text, expected) in cases {
            XCTAssertEqual(HomeDirectoryMask.masked(text, home: home), expected, text)
        }
    }

    func testNothingIsCutBeforeMaskingSoANameOrEmailStraddlingTheOldLimitIsHiddenWhole() {
        let shrinking = String(repeating: "/Users/bob/x\n", count: 2_520) + "  "
        XCTAssertEqual(shrinking.unicodeScalars.count, 32_762)
        let on = texts(.accounts, labels: ["Quillfeather"])
        let label = on.failure(shrinking + "Quillfeather tail")
        XCTAssertTrue(label.hasSuffix("  \(mask) tail"))
        XCTAssertFalse(label.contains("Quill"))
        XCTAssertFalse(label.contains("feather"))
        let email = on.failure(shrinking + "quill.f@feather.example tail")
        XCTAssertTrue(email.hasSuffix("  \(mask) tail"))
        XCTAssertFalse(email.contains("quill"))
        XCTAssertFalse(email.contains("@"))
        XCTAssertEqual(HomeDirectoryMask.masked(shrinking + "tail", home: home).unicodeScalars.count, 2_520 * 4 + 6)
    }

    func testAMillionAdversarialScalarsAreMaskedWholeAndOnlyTheVisibleTextIsCapped() {
        let unit = "/Users/alice/x "
        let inputs = [
            String(repeating: unit, count: 1_000_000 / unit.unicodeScalars.count),
            String(repeating: "/Users/", count: 150_000),
            String(repeating: "/Users/alice ", count: 80_000),
            String(repeating: "/Users/x ", count: 120_000),
            String(repeating: "/\u{0301}", count: 500_000),
            String(repeating: "/..", count: 300_000),
        ]
        for input in inputs {
            let masked = HomeDirectoryMask.masked("/Users/bob/../alice " + input, home: home)
            XCTAssertTrue(masked.unicodeScalars.starts(with: "~/../\(mask)/".unicodeScalars))
            XCTAssertFalse(masked.contains("alice"))
            XCTAssertFalse(masked.contains("Users/x"))
            XCTAssertFalse(masked.hasSuffix(ScrubbedText.ellipsis))
            let visible = texts(.accounts).failure(input)
            XCTAssertEqual(visible.unicodeScalars.count, AccountScrubber.maxLength + 1)
            XCTAssertTrue(visible.hasSuffix(ScrubbedText.ellipsis))
        }
        let tildes = HomeDirectoryMask.masked(String(repeating: "~a ", count: 300_000), home: home)
        XCTAssertEqual(tildes, String(repeating: "~\(mask) ", count: 300_000))
    }

    func testNoComponentThatResolvesToAChildOfTheUsersFolderOrTheHomeParentSurvivesUnmasked() {
        let users = ["Users", "users", "bob", "alice", "..", ".", "", "my docs", "a(b)"]
        let hosted = ["home", "HOME", "zed", "alice", "..", ".", "", "my docs", "a(b)"]
        let scenarios: [(alphabet: [String], home: String, expandedHome: [String], parent: String)] = [
            (users, "/Users/bob", ["Users", "bob"], "users"),
            (hosted, "/home/zed", ["home", "zed"], "home"),
        ]
        for scenario in scenarios {
            var random = SplitMix(state: 0x6A61_636B_696E)
            var masked = 0
            var collapsed = 0
            for _ in 0..<4_000 {
                let count = Int.random(in: 1...9, using: &random)
                let components = (0..<count).map { _ in scenario.alphabet.randomElement(using: &random)! }
                let path = "/" + components.joined(separator: "/")
                let output = HomeDirectoryMask.masked(path, home: scenario.home)
                XCTAssertEqual(unmaskedChildren(of: scenario.parent, in: output, home: scenario.expandedHome), [], "\(path) -> \(output)")
                if output.contains(mask) { masked += 1 }
                if output.hasPrefix("~") { collapsed += 1 }
            }
            XCTAssertGreaterThan(masked, 500)
            XCTAssertGreaterThan(collapsed, 100)
        }
    }

    func testNoSecretSurvivesAnyMixOfUsersSpellingsTildeNamesAndSpacesBetweenTokens() {
        let parents = ["Users", "users", "USERS", "u\u{17F}ers", "U\u{17F}ERS"]
        let secrets = ["zxqalice", "ZxqCarol", "zxq_dave"]
        let prefixes = ["", "..", ".", "/tmp/x", "/Users/bob", "/Users/bob/my docs"]
        let noise = ["Retry", "~3", "~10 min", "and", "/etc/hosts", "/Users/bob/x", "~/x", "~", "(", "see:"]
        var random = SplitMix(state: 0x7573_6572_73)
        var seenMasks = 0
        for _ in 0..<4_000 {
            var tokens: [String] = []
            var planted: [String] = []
            for _ in 0..<Int.random(in: 1...6, using: &random) {
                let secret = secrets.randomElement(using: &random)!
                switch Int.random(in: 0..<5, using: &random) {
                case 0:
                    let prefix = prefixes.randomElement(using: &random)!
                    tokens.append(prefix + "/" + parents.randomElement(using: &random)! + "/" + secret + "/x")
                    planted.append(secret)
                case 1:
                    tokens.append(parents.randomElement(using: &random)! + "/" + secret + "/x")
                    planted.append(secret)
                case 2:
                    tokens.append("~" + secret + "/x")
                    planted.append(secret)
                case 3:
                    tokens.append(["~/../", "~/x/../../"].randomElement(using: &random)! + secret + "/x")
                    planted.append(secret)
                default:
                    tokens.append(noise.randomElement(using: &random)!)
                }
            }
            let text = tokens.joined(separator: " ")
            let output = HomeDirectoryMask.masked(text, home: home).lowercased()
            for secret in planted { XCTAssertFalse(output.contains(secret.lowercased()), "\(text) -> \(output)") }
            if output.contains(mask) { seenMasks += 1 }
        }
        XCTAssertGreaterThan(seenMasks, 3_000)
    }

    private func unmaskedChildren(of parent: String, in output: String, home: [String]) -> [String] {
        var tokens = output.split(separator: "/", omittingEmptySubsequences: false).map(String.init)
        var stack: [String] = []
        if tokens.first == "~" {
            stack = home
            tokens.removeFirst()
        }
        var leaks: [String] = []
        for token in tokens {
            switch token {
            case "", ".": continue
            case "..": _ = stack.popLast()
            default:
                if stack.last?.lowercased() == parent, token != mask { leaks.append(token) }
                stack.append(token)
            }
        }
        return leaks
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
        XCTAssertEqual(texts(.accounts, identity: jane).binary("/Users/Jane Doe/bin/jackin"), "/Users/\(mask)/bin/jackin")
        XCTAssertEqual(texts(.off).failure("bob /Users/bob/x"), "bob /Users/bob/x")
        XCTAssertEqual(texts(.accounts, identity: UserIdentity(shortName: "", fullName: "")).failure("a b /x"), "a b /x")
        XCTAssertEqual(UserIdentity(shortName: "bob", fullName: "Robert Jo Builder").labels, ["bob", "Robert Jo Builder", "Robert", "Builder"])
    }

    func testOtherPathsAndWordsStayAsTheyAre() {
        for text in ["/opt/homebrew/bin/jackin", "/Users/", "http://example.com/a//b/./c", "no path here", ""] {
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

private struct SplitMix: RandomNumberGenerator {
    var state: UInt64

    mutating func next() -> UInt64 {
        state &+= 0x9E37_79B9_7F4A_7C15
        var value = state
        value = (value ^ (value >> 30)) &* 0xBF58_476D_1CE4_E5B9
        value = (value ^ (value >> 27)) &* 0x94D0_49BB_1331_11EB
        return value ^ (value >> 31)
    }
}
