// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

struct ProcessTerminalScripts: TerminalScriptProviding {
    private static let maxLabelScalars = 80
    private static let zeroWidthJoiner = Unicode.Scalar(0x200D)!
    private static let blankGlyphs: Set<UInt32> = [0x3164, 0x2800, 0x115F, 0x1160, 0xFFA0]

    let trust: FileTrust
    let systemDirectories: [String]
    private let locator: JackinLocator?
    private let environment: @Sendable () -> [String: String]

    init(
        trust: FileTrust = .current,
        locator: JackinLocator? = nil,
        systemDirectories: [String] = JackinLocator.defaultSystemDirectories,
        environment: @escaping @Sendable () -> [String: String] = { ProcessInfo.processInfo.environment }
    ) {
        self.trust = trust
        self.locator = locator
        self.systemDirectories = systemDirectories
        self.environment = environment
    }

    var isAvailable: Bool { true }

    func prepare(using connection: ValidatedJackinConnection) async {
        guard let locator else { return }
        let cached = locator.cachedLocation()
        guard cached.probe == nil || (connection.binaryPath == nil && cached.binaryPath == nil) else { return }
        _ = await locator.locate(using: connection, baseEnvironment: environment())
    }

    func script(for request: TerminalScriptRequest, using connection: ValidatedJackinConnection) throws(TerminalActionFailure) -> TerminalScript {
        let (verb, words) = try arguments(for: request)
        let currentEnv = environment()
        let cached = locator?.cachedLocation() ?? (probe: nil, binaryPath: nil)
        let envPrefix = try xdgPrefix(using: connection, environment: currentEnv, probe: cached.probe)
        let binary = try resolveBinary(using: connection, environment: currentEnv, cachedBinary: cached.binaryPath ?? cached.probe?.binaryPath)
        let checkedBinary = try Self.printable(binary, failureMessage: String(localized: "The jackin path is not printable text."))
        let command = "\(Self.quote(checkedBinary)) \(words.joined(separator: " "))"
        let token = UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased()
        return TerminalScript(
            fileName: "jackin-usage-\(verb)-\(token).command",
            contents: "#!/bin/sh\n/bin/rm -f -- \"$0\"\n\(envPrefix)exec \(command)\n",
            displayCommand: "\(envPrefix)\(command)"
        )
    }

    private func xdgPrefix(
        using connection: ValidatedJackinConnection,
        environment: [String: String],
        probe: LoginShellProbe?
    ) throws(TerminalActionFailure) -> String {
        let configDir = Self.absoluteCandidate(connection.configDirectory)
            ?? Self.absoluteCandidate(environment["XDG_CONFIG_HOME"])
            ?? Self.absoluteCandidate(probe?.xdgConfigHome)
        let cacheDir = Self.absoluteCandidate(environment["XDG_CACHE_HOME"])
            ?? Self.absoluteCandidate(probe?.xdgCacheHome)
        var prefix = ""
        for (key, value) in [("XDG_CONFIG_HOME", configDir), ("XDG_CACHE_HOME", cacheDir)] {
            guard let value else { continue }
            let checked = try Self.printable(value, failureMessage: String(localized: "The XDG directory is not printable text."))
            prefix += "\(key)=\(Self.quote(checked)) "
        }
        return prefix
    }

    private func resolveBinary(
        using connection: ValidatedJackinConnection,
        environment: [String: String],
        cachedBinary: String?
    ) throws(TerminalActionFailure) -> String {
        if let overridePath = connection.binaryPath {
            do throws(JackinConnectionFailure) {
                return try ValidatedJackinConnection.binaryPath(overridePath, trust: trust)
            } catch {
                throw .script(error.message)
            }
        }
        var searched = Set<String>()
        var firstTrustFailure: JackinConnectionFailure?
        if let cachedBinary {
            searched.insert(cachedBinary)
            do throws(JackinConnectionFailure) {
                return try ValidatedJackinConnection.binaryPath(cachedBinary, trust: trust)
            } catch {
                if error != .binaryNotExecutable {
                    firstTrustFailure = error
                }
            }
        }
        for directory in JackinLocator.searchDirectories(in: environment, systemDirectories: systemDirectories) {
            let candidate = URL(fileURLWithPath: directory).appending(path: "jackin", directoryHint: .notDirectory).path
            guard searched.insert(candidate).inserted else { continue }
            do throws(JackinConnectionFailure) {
                return try ValidatedJackinConnection.binaryPath(candidate, trust: trust)
            } catch {
                if error != .binaryNotExecutable {
                    firstTrustFailure = firstTrustFailure ?? error
                }
            }
        }
        if let firstTrustFailure {
            throw .script(firstTrustFailure.message)
        }
        throw .notInstalled
    }

    private func arguments(for request: TerminalScriptRequest) throws(TerminalActionFailure) -> (String, [String]) {
        switch request {
        case .connect(let provider):
            try Self.validateProvider(provider)
            return ("connect", ["account", "usage", "connect", "--", Self.quote(provider)])
        case .reconnect(let account):
            return ("reconnect", Self.accountCommand("reconnect", account: account))
        case .replaceKey(let account):
            return ("replace-key", Self.accountCommand("replace-key", account: account))
        case .rename(let account, let label):
            try Self.validateLabel(label)
            return ("rename", Self.accountCommand("rename", account: account) + ["--", Self.quote(label)])
        case .remove(let account):
            return ("rm", Self.accountCommand("rm", account: account))
        case .redeem(let account, let reset):
            guard let validReset = UInt32(exactly: reset), validReset > 0 else {
                throw .script(String(localized: "The reset grant number must be positive."))
            }
            return ("redeem", ["usage", "redeem", account.uuidString.lowercased(), String(validReset)])
        }
    }

    private static func accountCommand(_ verb: String, account: UUID) -> [String] {
        ["account", "usage", verb, account.uuidString.lowercased()]
    }

    private static func quote(_ text: String) -> String {
        var result = String.UnicodeScalarView()
        result.append("'")
        for scalar in text.unicodeScalars {
            if scalar == "'" {
                result.append(contentsOf: "'\\''".unicodeScalars)
            } else {
                result.append(scalar)
            }
        }
        result.append("'")
        return String(result)
    }

    private static func absoluteCandidate(_ raw: String?) -> String? {
        guard let trimmed = raw?.trimmingCharacters(in: CharacterSet(charactersIn: " ")),
              !trimmed.isEmpty,
              trimmed.hasPrefix("/") else {
            return nil
        }
        return trimmed
    }

    private static func printable(_ text: String, failureMessage: String) throws(TerminalActionFailure) -> String {
        guard !text.unicodeScalars.contains(where: { $0.properties.generalCategory == .control }) else {
            throw .script(failureMessage)
        }
        return text
    }

    private static func validateProvider(_ provider: String) throws(TerminalActionFailure) {
        let valid = (1...40).contains(provider.utf8.count)
            && !provider.hasPrefix("-")
            && provider.utf8.allSatisfy { ($0 >= 97 && $0 <= 122) || ($0 >= 48 && $0 <= 57) || $0 == 45 }
        guard valid else {
            throw .script(String(localized: "This provider cannot be connected."))
        }
    }

    private static func validateLabel(_ label: String) throws(TerminalActionFailure) {
        let scalars = Array(label.unicodeScalars)
        guard scalars.contains(where: hasBase) else {
            throw .script(String(localized: "The label is empty or renders as blank."))
        }
        guard !scalars.contains(where: isInvisible) else {
            throw .script(String(localized: "The label contains a control, line break or invisible formatting character."))
        }
        guard scalars.count <= maxLabelScalars else {
            throw .script(String(localized: "The label is longer than 80 characters."))
        }
    }

    private static func isInvisible(_ scalar: Unicode.Scalar) -> Bool {
        if blankGlyphs.contains(scalar.value) { return true }
        guard scalar != zeroWidthJoiner else { return false }
        switch scalar.properties.generalCategory {
        case .control, .lineSeparator, .paragraphSeparator, .format: return true
        default: return false
        }
    }

    private static func isCombining(_ scalar: Unicode.Scalar) -> Bool {
        switch scalar.value {
        case 0x034F, 0x180B...0x180D, 0x180F, 0xFE00...0xFE0F, 0xE0100...0xE01EF: return true
        default:
            switch scalar.properties.generalCategory {
            case .nonspacingMark, .enclosingMark: return true
            default: return false
            }
        }
    }

    private static func hasBase(_ scalar: Unicode.Scalar) -> Bool {
        !(scalar.properties.isWhitespace || isInvisible(scalar) || scalar == zeroWidthJoiner || isCombining(scalar))
    }
}
