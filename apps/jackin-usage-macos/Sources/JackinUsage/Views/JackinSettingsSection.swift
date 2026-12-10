// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import AppKit
import SwiftUI

enum JackinBinaryPicker {
    @MainActor
    static func present(completion: @escaping @MainActor (URL?) -> Void) {
        let panel = NSOpenPanel()
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        panel.treatsFilePackagesAsDirectories = true
        panel.message = String(localized: "Choose the jackin binary")
        panel.prompt = String(localized: "Choose")
        let finish: @MainActor (NSApplication.ModalResponse) -> Void = { response in
            completion(response == .OK ? panel.url : nil)
        }
        if let host = NSApp.keyWindow {
            panel.beginSheetModal(for: host, completionHandler: finish)
        } else {
            panel.begin(completionHandler: finish)
        }
    }
}

struct JackinSettingsSection: View {
    var chooseBinary: @MainActor (@escaping @MainActor (URL?) -> Void) -> Void = JackinBinaryPicker.present
    var reveal: (URL) -> Void = { NSWorkspace.shared.activateFileViewerSelecting([$0]) }

    @Environment(AppContainer.self) private var container

    var body: some View {
        @Bindable var settings = container.jackin
        let connection = container.connection
        Section {
            LabeledContent {
                HStack(spacing: 8) {
                    Text(settings.binaryPath ?? String(localized: "Automatic"))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                    Button("Choose…") {
                        chooseBinary { url in settings.binaryPath = url?.path ?? settings.binaryPath }
                    }
                    Button("Reveal") {
                        if let path = settings.binaryPath { reveal(URL(fileURLWithPath: path)) }
                    }
                    .disabled(settings.binaryPath == nil)
                    if settings.binaryPath != nil {
                        Button("Automatic") { settings.binaryPath = nil }
                    }
                }
            } label: {
                SettingsTitle("Binary", info: "Where the jackin command lives. Automatic searches your PATH and the usual install locations.")
            }
            LabeledContent("jackin Version") {
                if case .settingsInvalid = connection.detection {
                    Text("Settings invalid").foregroundStyle(Theme.notice)
                } else {
                    Text(connection.info?.version ?? String(localized: "Not detected")).foregroundStyle(.secondary)
                }
            }
            if case .settingsInvalid(let message) = connection.detection {
                Text(message).foregroundStyle(Theme.notice).fixedSize(horizontal: false, vertical: true)
            }
            LabeledContent("Schema") {
                Text(connection.info.map { String($0.schema) } ?? String(localized: "Not detected")).foregroundStyle(.secondary)
            }
            LabeledContent {
                TextField("Config Directory", text: Binding(
                    get: { settings.configDirectory ?? "" },
                    set: { settings.configDirectory = $0 }
                ), prompt: Text("Default"))
                    .labelsHidden()
                    .multilineTextAlignment(.trailing)
                    .textFieldStyle(.plain)
            } label: {
                SettingsTitle("Config Directory", info: "Sets XDG_CONFIG_HOME for jackin. Leave empty to use the default.")
            }
            Picker("Refresh Interval", selection: $settings.refreshInterval) {
                ForEach(RefreshInterval.allCases, id: \.self) { Text($0.label).tag($0) }
            }
            LabeledContent {
                Button("Test Connection") {
                    Task { await connection.runTest(with: settings.connection) }
                }
                .disabled(connection.test == .running)
            } label: {
                testResult(connection.test)
            }
        } header: {
            Text("Jackin")
        }
        .onChange(of: settings.connection) { connection.resetTest() }
    }

    @ViewBuilder
    private func testResult(_ state: JackinConnectionStatus.TestState) -> some View {
        switch state {
        case .idle:
            EmptyView()
        case .running:
            Text("Testing…").foregroundStyle(.secondary)
        case .passed(let info):
            Text("Connected to jackin \(info.version)").foregroundStyle(.secondary)
        case .failed(let message):
            Text(message).foregroundStyle(Theme.notice).fixedSize(horizontal: false, vertical: true)
        }
    }
}
