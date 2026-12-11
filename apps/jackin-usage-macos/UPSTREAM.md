# Upstream provenance

Jackin Usage's SwiftUI and AppKit layer is a port of the OpenUsage macOS app.

- Upstream: https://github.com/robinebers/openusage
- Commit: `487ab2dfb51a6928af4877dd1b9d4bf9871ef3d8` (`487ab2df`)
- Licence: MIT, copyright 2026 Robin Ebers (full text in the repository [NOTICE](../../NOTICE))
- Ported files carry `SPDX-FileCopyrightText: 2026 Robin Ebers`, `SPDX-FileCopyrightText: 2026 Alexey Zhokhov` and `SPDX-License-Identifier: MIT`. Files written for this port carry the Apache-2.0 header.
- Jackin Usage is derived from OpenUsage. It is not the official OpenUsage and is not affiliated with or endorsed by it.
- The OpenUsage name and logo are trademarks of Robin Ebers. Jackin Usage does not use them as its name or logo. The upstream trademark policy is in the `TRADEMARK.md` file of the upstream repository.
- The one-shot port script (copy, rename, comment strip, header) is not committed.

## Rename map

| Upstream | Jackin Usage |
|---|---|
| `OpenUsage*` types, targets, files | `JackinUsage*` |
| `openUsage*` identifiers | `jackinUsage*` |
| `openusage.*` UserDefaults keys | `jackinusage.*` |
| `OPENUSAGE_*` environment and build flags | `JACKINUSAGE_*` (test focus switch: `JACKIN_USAGE_FOCUS_TESTS`) |
| prose "OpenUsage" in user-facing strings | "Jackin Usage" |
| `com.robinebers.openusage` | `com.jackin-project.usage` (log subsystem) |
| `ProviderKind` (13 upstream providers) | `ProviderKind` with `claude codex muse grok kimi zai minimax mimo antigravity opencode openrouter openaiPlatform googleCloudBilling other` |
| `Account` (credentials, hub link, Antigravity profile) | `Account { id, kind, label }` |
| `Support/HideFromScreenShareSetting` (SkyLight probe) | manual toggle, `isConcealing` equals `isEnabled` |
| `Support/ProviderMarks` (SVG marks) | generated monogram badges: two letters per kind, colour from an FNV-1a hash of the provider id, `registerArtwork` slot for owner-cleared artwork |
| `Support/AboutPanel` (credits link to the author) | derivation notice, KeyboardShortcuts notice, app version, detected jackin version and schema |
| app and menu-bar mark (OpenUsage icon) | `Support/JackinMark` (jackin monogram drawn in code, template image) |
| `OpenUsageApp/AppEntry.swift` (`@main`) | `Sources/JackinUsageApp/main.swift` launches `AppDelegate`; provisional until the scaffold (#1434) lands |

## Counts

- Sources: 104 kept (48 mechanical, 56 adapted), 115 removed, 28 new
- Tests: 66 kept (24 mechanical, 42 adapted), 88 removed, 18 new

"Mechanical" means the file equals the upstream file after the rename, comment strip and header. "Adapted" means it also needed edits.

## Sources removed

### provider integrations, sign-in and credential handling; jackin reads the usage (54)

- `Sources/OpenUsage/Providers/` (7 files)
- `Sources/OpenUsage/Providers/Amp/` (2 files)
- `Sources/OpenUsage/Providers/Antigravity/` (4 files)
- `Sources/OpenUsage/Providers/Claude/` (6 files)
- `Sources/OpenUsage/Providers/Codex/` (5 files)
- `Sources/OpenUsage/Providers/Copilot/` (4 files)
- `Sources/OpenUsage/Providers/Cursor/` (6 files)
- `Sources/OpenUsage/Providers/Devin/` (3 files)
- `Sources/OpenUsage/Providers/Grok/` (2 files)
- `Sources/OpenUsage/Providers/Muse/` (2 files)
- `Sources/OpenUsage/Providers/Ollama/` (3 files)
- `Sources/OpenUsage/Providers/OpenCode/` (2 files)
- `Sources/OpenUsage/Providers/OpenRouter/` (4 files)
- `Sources/OpenUsage/Providers/ZAI/` (4 files)

### HTTP, OAuth, vaults, hubs client, screen-capture probe, telemetry, helper installer, limits export, usage reader, reset claims (18)

- `Sources/OpenUsage/Services/` (18 files)

### third-party brand marks; replaced by generated monogram marks (15)

- `Sources/OpenUsage/Resources/ProviderIcons/` (15 files)

### demo data mode (6)

- `Sources/OpenUsage/Development/DemoFactory.swift`
- `Sources/OpenUsage/Development/DemoProviderRuntime.swift`
- `Sources/OpenUsage/Development/DemoServices.swift`
- `Sources/OpenUsage/Development/DemoSession.swift`
- `Sources/OpenUsage/Development/DevelopmentDataMode.swift`
- `Sources/OpenUsage/Development/DevelopmentDataSettings.swift`

### hubs (4)

- `Sources/OpenUsage/Models/CLIProxyHub.swift`
- `Sources/OpenUsage/Views/AddHubStep.swift`
- `Sources/OpenUsage/Views/CLIProxyHubRow.swift`
- `Sources/OpenUsage/Views/HubDetailView.swift`

### auto-update (2)

- `Sources/OpenUsage/App/UpdaterController.swift`
- `Sources/OpenUsage/Views/UpdateBannerCard.swift`

### 0.7.x migration (2)

- `Sources/OpenUsage/Stores/APIKeyV1Files.swift`
- `Sources/OpenUsage/Stores/LayoutV1Keys.swift`

### renaming needs the removed account store; jackin owns labels (2)

- `Sources/OpenUsage/Stores/AccountRenameStore.swift`
- `Sources/OpenUsage/Views/InlineRenameField.swift`

### add-account flow (2)

- `Sources/OpenUsage/Views/AddAccountFlow.swift`
- `Sources/OpenUsage/Views/AddAccountSheet.swift`

### converted to Resources/Localizable.xcstrings, English only (1)

- `Sources/OpenUsage/Localizable.xcstrings`

### local account persistence; jackin owns accounts (1)

- `Sources/OpenUsage/Stores/AccountStore.swift`

### hub sync (1)

- `Sources/OpenUsage/Stores/CLIProxyHubSync.swift`

### replaced by the store-level pass (1)

- `Sources/OpenUsage/Stores/ProviderRefreshDeadline.swift`

### replaced by the store-level pass; jackin reports retry times (1)

- `Sources/OpenUsage/Stores/RefreshBackoff.swift`

### telemetry (1)

- `Sources/OpenUsage/Stores/TelemetryRecorder.swift`

### used only by the removed command-line target and icon bundle lookup (1)

- `Sources/OpenUsage/Support/ContainingAppBundle.swift`

### provider timestamp parsing; jackin sends unix seconds (1)

- `Sources/OpenUsage/Support/OpenUsageISO8601.swift`

### provider payload parsing; the two numeric helpers moved to Support/NumberParse.swift (1)

- `Sources/OpenUsage/Support/ProviderParse.swift`

### provider icon bundle lookup (1)

- `Sources/OpenUsage/Support/ResourceBundle.swift`

## Other upstream paths not ported

- `Sources/OpenUsageApp/` (`@main` SwiftUI entry; replaced by `Sources/JackinUsageApp/main.swift`, provisional until the scaffold, #1434)
- `Sources/OpenUsageCLI/` and `Tests/OpenUsageCLITests/` (jackin is the command line)
- `Package.swift`, `Package.resolved` (Sparkle and PostHog dependencies; this package has its own, shaped like the scaffold manifest of #1434 with the FFI binary target and `JackinUsageBindings`, which load only when `JACKIN_USAGE_FFI` is set and `Sources/JackinUsageBindings` and the xcframework both exist, so the variable alone never breaks package loading)
- `assets/`, `script/`, `.github/`, `docs/`, `skills-lock.json`, `.agents/`, `.claude/`, `.codex/` (OpenUsage packaging, release, branding and agent files)

## Sources ported

### Mechanical (48)

- `Sources/JackinUsage/App/PanelHeightController.swift`
- `Sources/JackinUsage/App/PanelOutsideClickMonitor.swift`
- `Sources/JackinUsage/App/SingleInstanceLock.swift`
- `Sources/JackinUsage/Models/AccountInitials.swift`
- `Sources/JackinUsage/Models/BurningFast.swift`
- `Sources/JackinUsage/Models/DashboardTab.swift`
- `Sources/JackinUsage/Models/LimitResourceDescriptor.swift`
- `Sources/JackinUsage/Models/MenuBarLimit.swift`
- `Sources/JackinUsage/Models/MetricKind.swift`
- `Sources/JackinUsage/Models/MetricLine.swift`
- `Sources/JackinUsage/Models/MetricValue.swift`
- `Sources/JackinUsage/Models/PriorityLimits.swift`
- `Sources/JackinUsage/Models/ResetDisplayMode.swift`
- `Sources/JackinUsage/Models/WidgetDescriptor.swift`
- `Sources/JackinUsage/Models/WidgetDisplayMode.swift`
- `Sources/JackinUsage/Stores/AppearanceSetting.swift`
- `Sources/JackinUsage/Stores/LaunchAtLoginSetting.swift`
- `Sources/JackinUsage/Stores/LayoutStore+Customization.swift`
- `Sources/JackinUsage/Stores/LogLevelSetting.swift`
- `Sources/JackinUsage/Stores/TimeFormatSetting.swift`
- `Sources/JackinUsage/Stores/TransientNotice.swift`
- `Sources/JackinUsage/Stores/UserDefaults+Settings.swift`
- `Sources/JackinUsage/Stores/WidgetRegistry.swift`
- `Sources/JackinUsage/Support/Animations.swift`
- `Sources/JackinUsage/Support/AppInfo.swift`
- `Sources/JackinUsage/Support/AppShortcuts.swift`
- `Sources/JackinUsage/Support/Haptics.swift`
- `Sources/JackinUsage/Support/Localization.swift`
- `Sources/JackinUsage/Support/MetricPeriod.swift`
- `Sources/JackinUsage/Support/Pace.swift`
- `Sources/JackinUsage/Support/PanelMetrics.swift`
- `Sources/JackinUsage/Support/PopoverKeyReader.swift`
- `Sources/JackinUsage/Support/ShareCardRenderer.swift`
- `Sources/JackinUsage/Support/Theme.swift`
- `Sources/JackinUsage/Views/BalancedLines.swift`
- `Sources/JackinUsage/Views/CapsuleSegments.swift`
- `Sources/JackinUsage/Views/CopyFeedbackButton.swift`
- `Sources/JackinUsage/Views/DashboardGrid.swift`
- `Sources/JackinUsage/Views/HoverHighlight.swift`
- `Sources/JackinUsage/Views/HoverPopoverState.swift`
- `Sources/JackinUsage/Views/HoverTooltip.swift`
- `Sources/JackinUsage/Views/LevelIndicator.swift`
- `Sources/JackinUsage/Views/MenuBarReadingRow.swift`
- `Sources/JackinUsage/Views/PanelHeightModifier.swift`
- `Sources/JackinUsage/Views/PopoverScrollView.swift`
- `Sources/JackinUsage/Views/ReorderGeometry.swift`
- `Sources/JackinUsage/Views/Skeleton.swift`
- `Sources/JackinUsage/Views/UsageBreakdownDetail.swift`

### Adapted (56)

- `Sources/JackinUsage/App/AppContainer.swift`
- `Sources/JackinUsage/App/JackinUsageApp.swift`
- `Sources/JackinUsage/App/StatusItemController.swift`
- `Sources/JackinUsage/Models/Account.swift`
- `Sources/JackinUsage/Models/DashboardRowModel.swift`
- `Sources/JackinUsage/Models/HistoryRow.swift`
- `Sources/JackinUsage/Models/MenuBarContent.swift`
- `Sources/JackinUsage/Models/PriorityBoard.swift`
- `Sources/JackinUsage/Models/Provider.swift`
- `Sources/JackinUsage/Models/ProviderSnapshot.swift`
- `Sources/JackinUsage/Models/UnifiedAccounts.swift`
- `Sources/JackinUsage/Models/UsageHistory.swift`
- `Sources/JackinUsage/Models/WidgetData.swift`
- `Sources/JackinUsage/Stores/HideFromScreenShareSetting.swift`
- `Sources/JackinUsage/Stores/LayoutPersistence.swift`
- `Sources/JackinUsage/Stores/LayoutStore+MenuBar.swift`
- `Sources/JackinUsage/Stores/LayoutStore.swift`
- `Sources/JackinUsage/Stores/PopoverState.swift`
- `Sources/JackinUsage/Stores/ProviderSnapshotCache.swift`
- `Sources/JackinUsage/Stores/QuotaNotificationEvaluator.swift`
- `Sources/JackinUsage/Stores/RefreshSetting.swift`
- `Sources/JackinUsage/Stores/WidgetDataStore.swift`
- `Sources/JackinUsage/Support/AboutPanel.swift`
- `Sources/JackinUsage/Support/AppLog.swift`
- `Sources/JackinUsage/Support/Formatters.swift`
- `Sources/JackinUsage/Support/LogRedaction.swift`
- `Sources/JackinUsage/Support/MenuBarStripLayout.swift`
- `Sources/JackinUsage/Support/MenuBarStripRenderer.swift`
- `Sources/JackinUsage/Support/MetricFormatter.swift`
- `Sources/JackinUsage/Support/PaceNotificationLogic.swift`
- `Sources/JackinUsage/Support/ProviderMarks.swift`
- `Sources/JackinUsage/Views/AccountDetailView.swift`
- `Sources/JackinUsage/Views/AccountListView.swift`
- `Sources/JackinUsage/Views/AccountsView.swift`
- `Sources/JackinUsage/Views/DashboardContentView.swift`
- `Sources/JackinUsage/Views/DashboardLiveRow.swift`
- `Sources/JackinUsage/Views/DashboardMenus.swift`
- `Sources/JackinUsage/Views/DashboardMetricRow.swift`
- `Sources/JackinUsage/Views/DashboardProviderSection.swift`
- `Sources/JackinUsage/Views/DashboardUnifiedRow.swift`
- `Sources/JackinUsage/Views/DashboardView.swift`
- `Sources/JackinUsage/Views/EmptyDashboardView.swift`
- `Sources/JackinUsage/Views/PopoverFooter.swift`
- `Sources/JackinUsage/Views/PopoverTopBar.swift`
- `Sources/JackinUsage/Views/PriorityDashboardView.swift`
- `Sources/JackinUsage/Views/RateLimitResetsDetail+Timeline.swift`
- `Sources/JackinUsage/Views/RateLimitResetsDetail.swift`
- `Sources/JackinUsage/Views/SettingsScreen.swift`
- `Sources/JackinUsage/Views/ShareCardView.swift`
- `Sources/JackinUsage/Views/WidgetGroupedListView.swift`
- `Sources/JackinUsage/Stores/LayoutStoreModels.swift`
- `Sources/JackinUsage/Support/AppNotifications.swift`
- `Sources/JackinUsage/Views/AccountListRow.swift`
- `Sources/JackinUsage/Views/AccountNameConcealment.swift`
- `Sources/JackinUsage/Views/DashboardFamilies.swift`
- `Sources/JackinUsage/Views/MotionAwareHoverPopover.swift`

## Tests

### Ported mechanically (24)

- `Tests/JackinUsageTests/AccountInitialsTests.swift`
- `Tests/JackinUsageTests/CapsuleSegmentsTests.swift`
- `Tests/JackinUsageTests/HoverPopoverStateTests.swift`
- `Tests/JackinUsageTests/InkMap.swift`
- `Tests/JackinUsageTests/LaunchAtLoginSettingTests.swift`
- `Tests/JackinUsageTests/LogLevelSettingTests.swift`
- `Tests/JackinUsageTests/MenuBarContentTests.swift`
- `Tests/JackinUsageTests/MenuBarPanelTests.swift`
- `Tests/JackinUsageTests/MenuBarStripGateTests.swift`
- `Tests/JackinUsageTests/MenuBarStripTrimTests.swift`
- `Tests/JackinUsageTests/MeterSeverityTests.swift`
- `Tests/JackinUsageTests/MetricFormatterTests.swift`
- `Tests/JackinUsageTests/PaceTests.swift`
- `Tests/JackinUsageTests/PanelGeometryTests.swift`
- `Tests/JackinUsageTests/PanelHeightBridgeTests.swift`
- `Tests/JackinUsageTests/PanelOutsideClickPolicyTests.swift`
- `Tests/JackinUsageTests/PanelScrollEdgeTests.swift`
- `Tests/JackinUsageTests/PointerEvents.swift`
- `Tests/JackinUsageTests/PopoverKeyTests.swift`
- `Tests/JackinUsageTests/ReorderGeometryTests.swift`
- `Tests/JackinUsageTests/SettingsUnmountTests.swift`
- `Tests/JackinUsageTests/SingleInstanceLockTests.swift`
- `Tests/JackinUsageTests/TransientNoticeTests.swift`
- `Tests/JackinUsageTests/UsageBreakdownDetailTests.swift`

### Ported and adapted (42)

- `Tests/JackinUsageTests/AccountMetricSettingsTests.swift`
- `Tests/JackinUsageTests/DashboardLabelFitTests.swift`
- `Tests/JackinUsageTests/DashboardLiveLayoutTests.swift`
- `Tests/JackinUsageTests/DashboardMenusTests.swift`
- `Tests/JackinUsageTests/DashboardRowModelTests.swift`
- `Tests/JackinUsageTests/DefaultTabTests.swift`
- `Tests/JackinUsageTests/DisplaySettingsTests.swift`
- `Tests/JackinUsageTests/EmptyDashboardTests.swift`
- `Tests/JackinUsageTests/HideFromScreenShareSettingTests.swift`
- `Tests/JackinUsageTests/HoverTooltipTests.swift`
- `Tests/JackinUsageTests/LaunchAttentionTests.swift`
- `Tests/JackinUsageTests/LayoutPersistenceTests.swift`
- `Tests/JackinUsageTests/LayoutStoreTests.swift`
- `Tests/JackinUsageTests/LogRedactionTests.swift`
- `Tests/JackinUsageTests/MenuBarPreferencesTests.swift`
- `Tests/JackinUsageTests/MenuBarSelectionTests.swift`
- `Tests/JackinUsageTests/MetricPinMenuTests.swift`
- `Tests/JackinUsageTests/MockData.swift`
- `Tests/JackinUsageTests/PaceMarkTests.swift`
- `Tests/JackinUsageTests/PaceNotificationLogicTests.swift`
- `Tests/JackinUsageTests/PanelContentHeightTests.swift`
- `Tests/JackinUsageTests/PopoverFooterTests.swift`
- `Tests/JackinUsageTests/PriorityBoardTests.swift`
- `Tests/JackinUsageTests/PriorityDashboardTests.swift`
- `Tests/JackinUsageTests/PriorityLimitsTests.swift`
- `Tests/JackinUsageTests/QuietTestProcess.swift`
- `Tests/JackinUsageTests/QuotaNotificationEvaluatorTests.swift`
- `Tests/JackinUsageTests/ResetDisplayTests.swift`
- `Tests/JackinUsageTests/ShareCardRendererTests.swift`
- `Tests/JackinUsageTests/StalenessLabelTests.swift`
- `Tests/JackinUsageTests/TestSupport.swift`
- `Tests/JackinUsageTests/UnifiedAccountsTests.swift`
- `Tests/JackinUsageTests/UnreportedRowsTests.swift`
- `Tests/JackinUsageTests/UsageHistoryTests.swift`
- `Tests/JackinUsageTests/WidgetDataStorePlanTests.swift`
- `Tests/JackinUsageTests/WidgetDataStoreTests.swift`
- `Tests/JackinUsageTests/AppNotificationsTests.swift`
- `Tests/JackinUsageTests/BurningFastTests.swift`
- `Tests/JackinUsageTests/DashboardFamilyTests.swift`
- `Tests/JackinUsageTests/NotificationSettingsTests.swift`
- `Tests/JackinUsageTests/RefreshSettingTests.swift`
- `Tests/JackinUsageTests/WidgetMeterStyleTests.swift`

### Removed (88)

Provider, login, OAuth, HTTP, hub, account-store, migration, Sparkle, telemetry, development-data, reset-claim and command-line tests, plus tests of removed views. `UseItOrLoseItPriorityTests.swift` is deleted: the pace-based Use It or Lose It it covered is replaced by Spend First, covered by `CopyPriorityTests` and `QuotaNotificationEvaluatorTests`.

## New files (46)

Apache-2.0 (written for this port):

- `Sources/JackinUsage/Models/AccountConcealment.swift`
- `Sources/JackinUsage/Models/AccountAttention.swift`
- `Sources/JackinUsage/Models/MenuBarDefault.swift`
- `Sources/JackinUsage/Models/SpendFirst.swift`
- `Sources/JackinUsage/Stores/UsageSource.swift`
- `Sources/JackinUsage/Support/TerminalActionRunning.swift`
- `Sources/JackinUsage/Jackin/AccountDetailsProviding.swift`
- `Sources/JackinUsage/Jackin/TerminalActionRunner.swift`
- `Sources/JackinUsage/Jackin/TerminalScript.swift`
- `Sources/JackinUsage/Models/AccountHealth+Acquisition.swift`
- `Sources/JackinUsage/Models/JackinDetails.swift`
- `Sources/JackinUsage/Models/ProviderConnectionRow.swift`
- `Sources/JackinUsage/Models/ResetGrantRow.swift`
- `Sources/JackinUsage/Stores/AccountDetailsStore.swift`
- `Sources/JackinUsage/Views/AccountActionsMenu.swift`
- `Sources/JackinUsage/Views/AttentionActionButton.swift`
- `Sources/JackinUsage/Views/ConnectProviderSheet.swift`
- `Tests/JackinUsageTests/AccountAcquisitionTests.swift`
- `Tests/JackinUsageTests/AccountAttentionTests.swift`
- `Tests/JackinUsageTests/AccountConcealmentTests.swift`
- `Tests/JackinUsageTests/AccountDetailsStoreTests.swift`
- `Sources/JackinUsage/Jackin/JackinConnection.swift`
- `Sources/JackinUsage/Stores/JackinConnectionStatus.swift`
- `Sources/JackinUsage/Stores/JackinSettings.swift`
- `Sources/JackinUsage/Support/JackinMark.swift`
- `Sources/JackinUsage/Views/JackinSettingsSection.swift`
- `Tests/JackinUsageTests/AboutPanelTests.swift`
- `Tests/JackinUsageTests/AccountNameConcealmentTests.swift`
- `Tests/JackinUsageTests/AccountSyncTests.swift`
- `Tests/JackinUsageTests/CopyPriorityTests.swift`
- `Tests/JackinUsageTests/MenuBarDefaultTests.swift`
- `Tests/JackinUsageTests/ProviderConnectionRowTests.swift`
- `Tests/JackinUsageTests/ProviderMarksTests.swift`
- `Tests/JackinUsageTests/RateLimitResetsDetailTests.swift`
- `Tests/JackinUsageTests/SettingsTests.swift`
- `Tests/JackinUsageTests/SpendFirstFixture.swift`
- `Tests/JackinUsageTests/TerminalActionRunnerTests.swift`
- `Tests/JackinUsageTests/UsageHistoryMappingTests.swift`
- `Sources/JackinUsage/Views/JackinSettingsTexts.swift`
- `Tests/JackinUsageTests/JackinSettingsTextsTests.swift`
- `Sources/JackinUsageApp/main.swift`
- `Tests/JackinUsageTests/ConcealedUsageTests.swift`

MIT (derived from upstream, carries both copyright lines; the catalog is JSON, so `REUSE.toml` carries them):

- `Sources/JackinUsage/Models/ProviderKind.swift` (upstream `ProviderKind`)
- `Sources/JackinUsage/Resources/Localizable.xcstrings` (upstream `Localizable.xcstrings`)
- `Sources/JackinUsage/Support/NumberParse.swift` (from `Support/ProviderParse.swift`)
- `Sources/JackinUsage/Views/SectionLabel.swift` (from `Views/PriorityDashboardView.swift`)

`Resources/` is a `.process` resource of the `JackinUsage` target, so SwiftPM compiles `Localizable.xcstrings` into the module resource bundle; the app bundle build of #1434 will carry that bundle.

## Removals beyond the sections above

Removed inside kept files, not as whole files:

- inline account rename (`AccountRenameStore`, `InlineRenameField`) and its menu entries
- provider and organization links in menus
- the reset-claim UI in `RateLimitResetsDetail`, replaced by the Redeem in Terminal inventory
- the update dot in the menu-bar strip
- Settings: the Updates group, the Terminal Helper row and the telemetry switch; General gains the Jackin group, Alerts gains the Spend First threshold
- the About credits link to the author, replaced by the derivation notice
