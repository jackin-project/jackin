// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import AppKit
import SwiftUI

struct ConnectionBannerCard: View {
    static let installCommand = "mise run install:local"

    struct Content: Equatable, Sendable {
        enum Kind: Equatable, Sendable {
            case notInstalled
            case updateCLI
            case updateApp
            case failing
            case noUsageYet
        }

        let kind: Kind
        let title: String
        let message: String
        let symbol: String
    }

    let state: JackinConnectionState
    var isRefreshing = false
    var detailError: String?
    var copyCommand: (String) -> Void = { command in
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(command, forType: .string)
    }
    var onChooseBinary: () -> Void = {}
    var onOpenSettings: () -> Void = {}
    var onRefresh: () -> Void = {}

    @State private var copiedCommand = false
    @State private var copyResetTask: Task<Void, Never>?

    var content: Content? {
        Self.content(for: state)
    }

    static func content(for state: JackinConnectionState) -> Content? {
        switch state {
        case .locating, .ready:
            return nil
        case .notInstalled:
            return Content(
                kind: .notInstalled,
                title: String(localized: "jackin not found"),
                message: String(localized: "Install jackin or choose its binary to track usage."),
                symbol: "terminal"
            )
        case .schemaMismatch(let found, let expected):
            if found < expected {
                return Content(
                    kind: .updateCLI,
                    title: String(localized: "Update jackin"),
                    message: String(localized: "jackin returned schema \(found), but Jackin Usage expects schema \(expected)."),
                    symbol: "arrow.up.circle"
                )
            }
            return Content(
                kind: .updateApp,
                title: String(localized: "Update Jackin Usage"),
                message: String(localized: "jackin returned schema \(found), which is newer than supported schema \(expected)."),
                symbol: "arrow.up.circle"
            )
        case .failing(let message):
            return Content(
                kind: .failing,
                title: String(localized: "Can't connect to jackin"),
                message: message,
                symbol: "exclamationmark.triangle.fill"
            )
        case .noUsageYet:
            return Content(
                kind: .noUsageYet,
                title: String(localized: "Nothing fetched yet"),
                message: String(localized: "Connected accounts have no usage readings yet."),
                symbol: "arrow.clockwise.circle"
            )
        }
    }

    var body: some View {
        if let content {
            VStack(alignment: .leading, spacing: 10) {
                HStack(alignment: .top, spacing: 8) {
                    Image(systemName: content.symbol)
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(iconStyle(for: content.kind))
                        .frame(width: 18, height: 18)
                        .accessibilityHidden(true)

                    VStack(alignment: .leading, spacing: 3) {
                        Text(content.title)
                            .font(.system(size: 13, weight: .semibold))
                        Text(content.message)
                            .font(.system(size: 12))
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }

                if let detailError {
                    Text(detailError)
                        .font(.system(size: 11))
                        .foregroundStyle(Theme.notice)
                        .fixedSize(horizontal: false, vertical: true)
                }

                actions(for: content.kind)
            }
            .padding(DashboardGrid.cardPadding)
            .frame(maxWidth: .infinity, alignment: .leading)
            .cardSurface()
        }
    }

    private func iconStyle(for kind: Content.Kind) -> AnyShapeStyle {
        switch kind {
        case .notInstalled, .noUsageYet:
            return AnyShapeStyle(.secondary)
        case .updateCLI, .updateApp, .failing:
            return Theme.notice
        }
    }

    @ViewBuilder
    private func actions(for kind: Content.Kind) -> some View {
        switch kind {
        case .notInstalled:
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 8) {
                    Button("Choose…", action: onChooseBinary)
                        .buttonStyle(.borderedProminent)
                    copyCommandButton(title: String(localized: "Copy install command"))
                }
                Button("Open Settings", action: onOpenSettings)
                    .buttonStyle(.link)
            }
            .controlSize(.small)
        case .updateCLI:
            HStack(spacing: 8) {
                copyCommandButton(title: String(localized: "Copy update command"))
                Button("Retry", action: onRefresh)
                    .buttonStyle(.bordered)
                    .disabled(isRefreshing)
            }
            .controlSize(.small)
        case .updateApp, .failing:
            HStack(spacing: 8) {
                Button("Retry", action: onRefresh)
                    .buttonStyle(.borderedProminent)
                    .disabled(isRefreshing)
                Button("Open Settings", action: onOpenSettings)
                    .buttonStyle(.bordered)
            }
            .controlSize(.small)
        case .noUsageYet:
            HStack(spacing: 8) {
                Button("Refresh", action: onRefresh)
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
                    .keyboardShortcut("r", modifiers: .command)
                    .disabled(isRefreshing)
                if isRefreshing {
                    MotionAwareProgressView(controlSize: .mini)
                }
            }
        }
    }

    private func copyCommandButton(title: String) -> some View {
        Button {
            copyCommand(Self.installCommand)
            copiedCommand = true
            copyResetTask?.cancel()
            copyResetTask = Task { @MainActor in
                try? await Task.sleep(for: .seconds(2))
                guard !Task.isCancelled else { return }
                copiedCommand = false
            }
        } label: {
            Text(copiedCommand ? String(localized: "Copied") : title)
        }
        .buttonStyle(.bordered)
    }
}
