// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

extension LocalizedStringResource {
    var english: String {
        var resource = self
        resource.locale = Locale(identifier: "en")
        return String(localized: resource)
    }
}

extension String {
    var localized: String { String(localized: LocalizationValue(self)) }
}

protocol UserFacingError: LocalizedError {
    var message: LocalizedStringResource { get }
}

extension UserFacingError {
    var errorDescription: String? { String(localized: message) }
}

extension Error {
    var logDescription: String {
        (self as? UserFacingError)?.message.english ?? localizedDescription
    }
}
