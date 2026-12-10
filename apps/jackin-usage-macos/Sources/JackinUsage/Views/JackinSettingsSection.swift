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
    @State private var configDraft: String?
    @State private var editFailure: String?
    @FocusState private var editsConfig: Bool

    private var concealed: ConcealedUsage { container.dataStore.concealed }

    var body: some View {
        @Bindable var settings = container.jackin
        let connection = container.connection
        let texts = JackinSettingsTexts(scrubber: concealed.scrubber)
        Section {
            LabeledContent {
                HStack(spacing: 8) {
                    Text(texts.binary(settings.binaryPath) ?? String(localized: "Automatic"))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                    Button("Choose…") {
                        chooseBinary { url in if let url { commitBinaryPath(url.path) } }
                    }
                    Button("Reveal") {
                        if let path = settings.binaryPath { reveal(URL(fileURLWithPath: path)) }
                    }
                    .disabled(settings.binaryPath == nil)
                    if settings.binaryPath != nil {
                        Button("Automatic") { commitBinaryPath(nil) }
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
                Text(texts.failure(message)).foregroundStyle(Theme.notice).fixedSize(horizontal: false, vertical: true)
            }
            LabeledContent("Schema") {
                Text(connection.info.map { String($0.schema) } ?? String(localized: "Not detected")).foregroundStyle(.secondary)
            }
            LabeledContent {
                TextField("Config Directory", text: Binding(
                    get: { texts.configDirectory(draft: configDraft, saved: settings.configDirectory) },
                    set: { configDraft = $0 }
                ), prompt: Text("Default"))
                    .focused($editsConfig)
                    .onSubmit(commitConfigDirectory)
                    .labelsHidden()
                    .multilineTextAlignment(.trailing)
                    .textFieldStyle(.plain)
                    .disabled(concealed.concealment != .off)
            } label: {
                SettingsTitle("Config Directory", info: "Sets XDG_CONFIG_HOME for jackin. Leave empty to use the default.")
            }
            if let editFailure {
                Text(texts.failure(editFailure)).foregroundStyle(Theme.notice).fixedSize(horizontal: false, vertical: true)
            }
            Picker("Refresh Interval", selection: $settings.refreshInterval) {
                ForEach(RefreshInterval.allCases, id: \.self) { Text($0.label).tag($0) }
            }
            LabeledContent {
                Button("Test Connection") {
                    commitConfigDirectory()
                    Task { await connection.runTest(with: settings.connection) }
                }
                .disabled(connection.test == .running)
            } label: {
                testResult(connection.test, texts: texts)
            }
        } header: {
            Text("Jackin")
        }
        .onChange(of: editsConfig) { _, focused in
            if !focused { commitConfigDirectory() }
        }
    }

    private func commitBinaryPath(_ path: String?) {
        commit { () throws(JackinConnectionFailure) in try container.jackin.commitBinaryPath(path) }
    }

    private func commitConfigDirectory() {
        guard let draft = configDraft else { return }
        if commit({ () throws(JackinConnectionFailure) in try container.jackin.commitConfigDirectory(draft) }) { configDraft = nil }
    }

    @discardableResult
    private func commit(_ change: () throws(JackinConnectionFailure) -> Void) -> Bool {
        do throws(JackinConnectionFailure) {
            try change()
            editFailure = nil
            return true
        } catch {
            editFailure = error.message
            return false
        }
    }

    @ViewBuilder
    private func testResult(_ state: JackinConnectionStatus.TestState, texts: JackinSettingsTexts) -> some View {
        switch state {
        case .idle:
            EmptyView()
        case .running:
            Text("Testing…").foregroundStyle(.secondary)
        case .passed(let info):
            Text("Connected to jackin \(info.version)").foregroundStyle(.secondary)
        case .failed(let message):
            Text(texts.failure(message)).foregroundStyle(Theme.notice).fixedSize(horizontal: false, vertical: true)
        }
    }
}
