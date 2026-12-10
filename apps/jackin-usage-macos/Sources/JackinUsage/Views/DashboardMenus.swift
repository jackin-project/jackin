// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import SwiftUI

enum DashboardCommand: Equatable {
    case refresh([String])
    case manageAccounts
    case editAccount(String)
    case shareScreenshot([String])
    case showInMenuBar([String], Bool)
    case hide([String])
    case unifyAccounts(ProviderKind, Bool)
}

struct DashboardMenuItem: Equatable {
    let title: String
    var command: DashboardCommand?
    var systemImage: String?
    var isChecked: Bool?
}

enum DashboardMenus {
    typealias Sections = [[DashboardMenuItem]]

    static func provider(_ family: DashboardFamily) -> Sections {
        let unify = family.accountIDs.count > 1 && ProviderKind.unifiable.contains(family.provider.kind) ? [DashboardMenuItem(
            title: String(localized: "Unify Multiple Accounts"), command: .unifyAccounts(family.provider.kind, !family.isUnified), isChecked: family.isUnified
        )] : []
        return [
            [DashboardMenuItem(title: String(localized: "Refresh"), command: .refresh(family.accountIDs))],
            [DashboardMenuItem(title: String(localized: "Manage Accounts…"), command: .manageAccounts)] + unify,
            [DashboardMenuItem(title: String(localized: "Share Screenshot"), command: .shareScreenshot(family.accounts.map(\.id)))],
        ].filter { !$0.isEmpty }
    }

    static func metric(_ metricIDs: [String], inMenuBar: Bool) -> [DashboardMenuItem] {
        [
            DashboardMenuItem(title: String(localized: "Show in Menu Bar"), command: .showInMenuBar(metricIDs, !inMenuBar), isChecked: inMenuBar),
            DashboardMenuItem(title: String(localized: "Hide"), command: .hide(metricIDs), systemImage: "eye.slash"),
        ]
    }

    static func account(_ account: DashboardAccount, status: String?) -> Sections {
        [
            status.map { [DashboardMenuItem(title: $0)] } ?? [],
            [
                DashboardMenuItem(title: String(localized: "Refresh"), command: .refresh([account.id])),
                DashboardMenuItem(title: String(localized: "Edit Account…"), command: .editAccount(account.id)),
            ],
            [DashboardMenuItem(title: String(localized: "Share Screenshot"), command: .shareScreenshot([account.id]))],
        ].filter { !$0.isEmpty }
    }
}

struct DashboardMenu: View {
    let sections: DashboardMenus.Sections
    let perform: (DashboardCommand) -> Void

    var body: some View {
        ForEach(sections.indices, id: \.self) { index in
            if index > 0 { Divider() }
            ForEach(sections[index].indices, id: \.self) { item in
                let entry = sections[index][item]
                if let isChecked = entry.isChecked {
                    Toggle(entry.title, isOn: Binding(
                        get: { isChecked },
                        set: { _ in if let command = entry.command { perform(command) } }
                    ))
                } else {
                    Button {
                        if let command = entry.command { perform(command) }
                    } label: {
                        if let systemImage = entry.systemImage {
                            Label(entry.title, systemImage: systemImage)
                        } else {
                            Text(entry.title)
                        }
                    }
                    .disabled(entry.command == nil)
                }
            }
        }
    }
}
