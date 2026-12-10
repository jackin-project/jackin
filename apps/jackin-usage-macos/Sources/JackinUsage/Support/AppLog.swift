// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation
import os

enum LogTag: String, Sendable {
    case refresh
    case cache
    case config
    case statusItem = "statusitem"
    case lifecycle
    case notifications
}

enum AppLog {
    static let subsystem = "com.jackin-project.usage"

    private enum Level {
        case error, warn, notice, info, debug

        var osType: OSLogType {
            switch self {
            case .error: .error
            case .warn, .notice: .default
            case .info: .info
            case .debug: .debug
            }
        }

        var setting: LogLevelSetting {
            switch self {
            case .error: .error
            case .warn: .warn
            case .notice, .info: .info
            case .debug: .debug
            }
        }
    }

    private static let loggerLock = NSLock()
    private nonisolated(unsafe) static var loggers: [String: Logger] = [:]

    static func bootstrap() {
        info(.config, "Jackin Usage \(AppInfo.version) starting")
    }

    static func error(_ tag: LogTag, _ message: @autoclosure () -> String) { emit(.error, tag.rawValue, message) }
    static func warn(_ tag: LogTag, _ message: @autoclosure () -> String) { emit(.warn, tag.rawValue, message) }
    static func info(_ tag: LogTag, _ message: @autoclosure () -> String) { emit(.info, tag.rawValue, message) }
    static func notice(_ tag: LogTag, _ message: @autoclosure () -> String) { emit(.notice, tag.rawValue, message) }
    static func debug(_ tag: LogTag, _ message: @autoclosure () -> String) { emit(.debug, tag.rawValue, message) }

    private static func emit(_ level: Level, _ tag: String, _ message: () -> String) {
        guard LogLevelSetting.current.includes(level.setting) else { return }
        let redacted = LogRedaction.redactLogMessage(message())
        logger(for: tag).log(level: level.osType, "[\(tag, privacy: .public)] \(redacted, privacy: .public)")
    }

    private static func logger(for tag: String) -> Logger {
        loggerLock.lock()
        defer { loggerLock.unlock() }
        if let existing = loggers[tag] { return existing }
        let logger = Logger(subsystem: subsystem, category: tag)
        loggers[tag] = logger
        return logger
    }
}
