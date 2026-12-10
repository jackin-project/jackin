// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

enum LogRedaction {
    static func redactLogMessage(_ message: String) -> String {
        message
            .replacing(/eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+/, with: "[REDACTED]")
            .replacing(/(?:sk-|pk-|api_|key_|secret_)[A-Za-z0-9_-]{12,}/, with: "[REDACTED]")
            .replacing(/[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+/, with: "[EMAIL]")
            .replacing(/account=[^,\s]+/, with: "account=[REDACTED]")
            .replacing(/\/(?:Users|home|opt|private|var|tmp|Applications)\/[^\s"')]+/, with: "[PATH]")
    }
}
