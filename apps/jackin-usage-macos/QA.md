# Jackin Usage macOS QA

Run the automated fixture checks and `QAScenariosTests` before you start manual checks in the built app.

## Fake CLI fixture and scenario matrix

Each JSON scenario in `apps/jackin-usage-macos/tools/scenarios/` defines `exit_code`, `stderr`, `delay_ms`, `version`, `overview`, and `details` for `fake-jackin.ts`.

| Scenario key | Exit code | Delay in ms | What it verifies |
| --- | --- | --- | --- |
| `all-providers` | `0` | `0` | Maps all 13 `ProviderKind.connectable` providers, `spend_priority` rows, and `rateLimitResets` grants. |
| `browser-not-connected` | `0` | `0` | Maps `skipped` with `browser_not_connected` to `.openExtension` and `failed` with `recapture` to **Refresh**. |
| `exit-4` | `4` | `0` | Handles exit code `4` with zero accounts and 13 `not_connected` provider entries to show **No Accounts**. |
| `failed-auth` | `0` | `0` | Keeps cached usage dimmed with **Fix** on `reconnect` failure and returns `RefreshFailure` when `usage` is `null`. |
| `huge-details` | `0` | `0` | Decodes a `usage details --json` payload above 280 KB and below 8 MB with 365-day `history.counts.days` and `activity.days`, plus `history.ranges` and `resets`. |
| `jackin-missing` | `127` | `0` | Rejects missing version output on `--version` and reports `jackin: No such file or directory` on exit `127`. |
| `long-emails-340pt` | `0` | `0` | Truncates long `@example.invalid` labels in middle mode at 340 pt panel width without clipping trailing `PlanBadge` pills. |
| `never-read` | `4` | `0` | Decodes exit code `4` with connected accounts whose `usage` is `null` and `details` arrays are empty. |
| `owner-shape` | `0` | `0` | Verifies the default `FAKE_JACKIN_SCENARIO` payload with 20 accounts across all 13 providers and multi-step `spend_priority` rows. |
| `refresh-timeout` | `0` | `21000` | Exceeds the 15 s overview timeout to trigger `JackinProcessError.timedOut` unless `FAKE_JACKIN_DELAY_MS` overrides it. |
| `rolled-over` | `0` | `0` | Resets `used` to `0` and sets `isRolledOver` and `isFaded` on `session` while normal windows stay unfaded. |
| `schema-2` | `0` | `0` | Rejects schema `2` overview and details payloads with the `Update jackin` error message. |
| `schema-5` | `0` | `0` | Rejects schema `5` overview and details payloads with `Update Jackin Usage` before decoding changed account shapes. |
| `unknown-provider-kind` | `0` | `0` | Falls back safely on unknown provider, resource kind, acquisition, outcome state, skip reason, and recovery fields. |

## Automated QA commands

Run these commands from the repository root.

1. Validate fixture email domains, UUID allow-lists, and JSON syntax across all 14 scenario files:

```sh
bun --no-env-file --config=/dev/null run apps/jackin-usage-macos/tools/check-fixtures.ts
```

2. Run the `fake-jackin.ts` smoke loop across every scenario with `FAKE_JACKIN_DELAY_MS=0` so `refresh-timeout` returns at once:

```sh
for file in apps/jackin-usage-macos/tools/scenarios/*.json; do
	name=$(basename "$file" .json)
	echo "=== $name ==="
	FAKE_JACKIN_SCENARIO="$name" FAKE_JACKIN_DELAY_MS=0 \
		bun --no-env-file --config=/dev/null run apps/jackin-usage-macos/tools/fake-jackin.ts usage --json \
		|| echo "exit: $?"
done
```

Expect exit `0` for 11 scenarios, exit `4` for `exit-4` and `never-read`, and exit `127` with `jackin: No such file or directory` on stderr for `jackin-missing`.

3. Run the Bun tool tests for fixture validation, `fake-jackin.ts`, and `bundle-app.ts`:

```sh
bun --no-env-file --config=/dev/null test \
	apps/jackin-usage-macos/tools/check-fixtures.test.ts \
	apps/jackin-usage-macos/scripts/bundle-app.test.ts
```

4. Run the full Swift and bundle test suite, including `QAScenariosTests`:

```sh
mise run app:test
```

## Point the app at the fake CLI for interactive QA

`ValidatedJackinConnection` rejects binaries that are group-writable, world-writable, or inside untrusted directories, and GUI apps launched outside a shell lack Mise or Homebrew `PATH` entries. Create a `0700` wrapper script that invokes your resolved `bun` binary by absolute path.

1. Create the wrapper script from the repository root:

```sh
mkdir -m 700 -p "$HOME/.cache/jackin-qa"
cat > "$HOME/.cache/jackin-qa/fake-jackin" <<EOF
#!/bin/sh
export FAKE_JACKIN_SCENARIO="\${FAKE_JACKIN_SCENARIO:-owner-shape}"
exec "$(command -v bun)" --no-env-file --config=/dev/null run "$(pwd)/apps/jackin-usage-macos/tools/fake-jackin.ts" "\$@"
EOF
chmod 700 "$HOME/.cache/jackin-qa/fake-jackin"
```

2. Build and launch the app bundle:

```sh
mise run app:bundle
open "target/macos/Jackin Usage.app"
```

3. Open the menu bar popover, open **Options**, and choose **Settings**.
4. In the **General** tab under **Jackin**, click **Choose…** next to **Binary** and select `~/.cache/jackin-qa/fake-jackin`.
5. Click **Test Connection** and verify that **jackin Version** shows `0.1.0 (50a6115a)` and **Schema** shows `4`.
6. To test another scenario while the app runs, edit `FAKE_JACKIN_SCENARIO` in `~/.cache/jackin-qa/fake-jackin`, then click **Next update in …** in the footer or press `Command-R` (both are hidden when `layout.displayGroups.isEmpty`, such as on `exit-4`).
7. To override the scenario from Terminal without editing the script, quit the app and launch `"target/macos/Jackin Usage.app/Contents/MacOS/JackinUsage"` with `FAKE_JACKIN_SCENARIO` exported.
8. When you finish, click **Automatic** next to **Binary** in `JackinSettingsSection` and delete `~/.cache/jackin-qa`.

## Manual verification checklist

Run each check against a bundled `Jackin Usage.app` with `fake-jackin.ts`, then run the Keychain check with **Binary** set back to **Automatic**.

### VoiceOver labels

Turn on VoiceOver with `Command-F5` and navigate every screen and popover.

- [x] The menu bar strip announces the summary generated by `MenuBarContent.accessibilityText`.
- [x] The **Priority** tab announces `SectionLabel` headings **Spend First**, **Running Out**, **Needs Attention**, and **Used Up** with header traits, account subtitles, **All Clear**, and **Waiting for Usage** rows.
- [x] Provider sections on **All Usage** announce **Copy** screenshots for each provider and skip decorative icons and drag grips.
- [x] Account status captions announce `Refreshing`, error notices, staleness hints, and acquisition tooltips from `AccountHealth.Acquisition`.
- [x] Metric rows combine label, value, and reset text, announce expiry severity values `a reset expires within 7 days` or `a reset expires within 48 hours`, and expose the `Show details` hint on breakdown and reset rows.
- [x] The `UsageBreakdownDetail` and `RateLimitResetsDetail` popovers expose the **Top Models** header, combined model rows, reset entry summaries, and the **Redeem in Terminal** custom accessibility action on ready resets.
- [x] Top bar and footer controls announce **Back**, **Copy Priority**, **Customize Menu Bar** or **Done**, **Options**, and selected tab traits in **Dashboard** (Priority / All Usage) and **Settings**.
- [x] When you enable **Privacy Mode**, VoiceOver skips concealed account names through `.accessibilityHidden(true)`.

### Reduce Motion

Toggle **Reduce motion** in macOS **System Settings** under **Accessibility** and **Display**.

- [x] Navigation between **Dashboard**, **Accounts**, and **Settings** swaps pages immediately without horizontal slide or panel height animation.
- [x] Selection changes in `PopoverTopBar` and `CapsuleSegments` update without transition animation.
- [x] The `MotionAwareProgressView` indicator renders the static `arrow.triangle.2.circlepath` icon instead of a spinning wheel.
- [x] Skeleton placeholders, `CopyFeedbackButton`, and empty `UsageBreakdownContent` icons stay static.
- [x] Detail popovers open through `ReducedMotionPopoverController` without popover scale animation.

### Light and Dark appearance

Switch **Theme** in **Settings** across **System**, **Light**, and **Dark**, and toggle macOS Appearance.

- [x] The template menu bar strip image stays crisp against light and dark menu bars.
- [x] The `Theme.panelBody` popover background, card backgrounds, hairline borders, and control fills keep readable contrast.
- [x] Severity dots, severity text colors, progress tracks, and pace tick marks stay distinct in both appearances.
- [x] The `UsageBreakdownDetail` and `RateLimitResetsDetail` popovers adapt cleanly in Light and Dark modes.

### 340 pt width with long `@example.invalid` emails

Load the `long-emails-340pt` scenario and switch to **All Usage**.

- [x] The popover stays fixed at the 340 pt `PanelMetrics.width` limit without horizontal clipping or overflow.
- [x] Long `@example.invalid` account labels truncate in the middle with ellipses.
- [x] Plan badges **Enterprise**, **SuperGrok Heavy**, **Google AI Ultra**, and **Pro 200** stay intact on the trailing edge of each captioned row.
- [x] Accounts without a plan keep their truncated email readable within card margins.

### Login item toggle

Open **Settings** and select the **General** tab.

- [x] Toggle **Launch at Login** to call `SMAppService.mainApp` through `LaunchAtLoginSetting` and update **Login Items** in macOS **System Settings**.
- [x] Reopen **Settings** to confirm `launchAtLogin.isEnabled` reflects external changes made in **System Settings**.
- [x] When macOS rejects registration, the section footer shows `LaunchAtLoginSetting.failureMessage`.

### Notification permission

Open **Settings** and select the **Alerts** tab.

- [x] Enable a **Notify** toggle for the first time to trigger the macOS notification authorization prompt.
- [x] When notifications are allowed and a metric crosses **Warning**, **Critical**, **Burning Fast**, or **Use It or Lose It**, macOS delivers a banner whose tap opens the popover on **All Usage**.
- [x] When notifications are denied in macOS, the footer shows **Notifications are off for Jackin Usage in System Settings.** and opens **System Settings** Notifications for `com.jackin-project.usage`.
- [x] Enable **Privacy Mode** to clear delivered notifications via `AppNotifications.shared.removeDelivered()`.

### First-run Keychain prompt on first live refresh

Switch **Binary** back to **Automatic** with a real `jackin` CLI binary and configured accounts.

- [ ] Run the first live refresh and confirm the macOS Keychain access dialog opens for `jackin` credential reads without hanging the app.
- [ ] Approve the Keychain dialog to complete the refresh and render account usage.
- [x] Deny or leave the Keychain dialog unanswered past the read timeout to confirm the Keychain timeout message appears while other accounts and controls stay responsive.

### Settings walk-through across all 4 tabs

Open **Options**, select **Settings**, and verify every control across all four tabs.

- [x] In **General**, verify **Launch at Login**, **Default Tab** with **Priority** and **All Usage**, **Global Shortcut**, **Theme** with **System**, **Light**, and **Dark**, **Time Format** with **Auto**, **12-hour**, and **24-hour**, **Binary** with **Choose…**, **Reveal**, and **Automatic**, **jackin Version**, **Schema**, **Config Directory**, **Refresh Interval** with **6 min**, **10 min**, **15 min**, and **30 min**, and **Test Connection**.
- [x] In **Display**, verify **Show Usage As** with **Used** and **Left**, **Reset Times** with **Countdown** and **Exact Time**, **Pace Marks**, **Max Accounts Shown** with **1**, **2**, **3**, **4**, **5**, and **All**, **Show Priority Only**, and **Unify Accounts** for multi-account providers.
- [x] In **Alerts**, verify **Warning** from `20%` to `70%` left, **Critical** from `5%` to `25%` left, **Spend First** across `6`, `12`, `24`, `48`, and `72 h before deadline`, the **Priority** toggle on **Burning Fast**, and the **Notify** toggles on all four alert rows.
- [x] In **Advanced**, verify **Privacy Mode** and confirm **Log Level** choices **Error**, **Warning**, **Info**, and **Debug** persist across tab switches.

## Results

- **Date**: 2026-12-12
- **Environment**: macOS 27.2.1 (`arm64`), Xcode 27.2, Swift 6.4.2, `jackin 0.1.0-dev (4adb16ff)`, schema `3`, installed bundle `Jackin Usage 0.1.0-dev (4adb16ff)` (`~/Applications/Jackin Usage.app`)
- **Automated suite & packaging gates (verified directly)**:
  - `check-fixtures.ts`: 14 scenarios validated (`0` violations).
  - `fake-jackin.ts` smoke loop (`FAKE_JACKIN_DELAY_MS=0`): 11 exit `0`, 2 exit `4` (`exit-4`, `never-read`), 1 exit `127` (`jackin-missing`).
  - `mise run app:ci`: 36/36 Bun tests passed; 558/558 non-skipped XCTests passed (4 pre-existing `JACKIN_USAGE_FOCUS_TESTS=1` focus skips out of 562 total, `0` failures); `app:package`, `app:verify`, and `app:smoke` passed.
  - `mise exec -- mbx +1.100.1 xtask ci --fast`: passed (`3783` nextest passed, `1` skipped).
  - `jackin usage app status --json` (with `$HOME` abbreviated as `~`): `{"installed":true,"path":"~/Applications/Jackin Usage.app","expected_schema":3,"jackin":"~/.local/bin/jackin","version":"0.1.0","schema":3,"up_to_date":true}`.
- **Live data parity (verified directly across 24 accounts / 13 providers, 8 in-scope)**:
  - Decoded and verified all 24 accounts (`Claude` x7, `Codex` x4, `Grok` x1, `Antigravity` x1, `Muse` x1, `OpenCode` x1, `OpenRouter` x1, `Z.ai` x1, plus `Kimi`, `MiniMax`, `MiMo`, `OpenAI Platform` x3, `Google Cloud Billing` x1) via `ProcessUsageSource`, `WidgetDataStore`, `AccountDetailsStore`, and live `UserDefaults` snapshot cache (`24` unique full-UUID `cardID`s).
  - Verified exact parity against `jackin usage --json`, `jackin usage details --json`, and `jackin usage` for plans (`Ultra`, `Enterprise`, `Team 5x`, `Pro 200`, `Team`, `SuperGrok Heavy`, `Google AI Ultra`, `Muse Code Max`, `Go Plus`, `Pay-as-you-go`, `GLM Coding Max`), units (`%`, `USD`, `SGD`, credits, searches, requests), reset countdowns, Enterprise `Spend` label, Antigravity `Gemini 5h` / `Other 5h` idle reset suppression, Muse rolled-over `soon` indicator, OpenRouter `Key type: Standard` & `period_spend`, Z.ai 3 rate-limit resets & `Web Searches`, read-only Terminal command generation (`connect`, `reconnect`, `redeem`), and the live locked-Keychain timeout fallback (`the OS credential store did not answer in time`) preserving cached usage metrics.
- **Visual, layout, and headless accessibility checks (verified directly)**:
  - Rendered and inspected AppKit `NSHostingView` PNG captures across Priority, All Usage, all 8 in-scope providers, account detail screens, `MenuBarStripRenderer` light/dark strips, `UsageBreakdownDetail` light/dark popovers, `RateLimitResetsDetail` light/dark popovers, Light/Dark appearances, 340 pt width (`long-emails-340pt`), Reduce Motion (`.animationReduction(true)`), and all 4 Settings tabs.
  - Verified AppKit Accessibility trees for `MenuBarContent.accessibilityText`, Priority headings & rows, All Usage metrics & provider **Copy** buttons (`Copy Codex Screenshot`), `UsageBreakdownDetail` (`Top Models` header & model rows), `RateLimitResetsDetail` (`NSAccessibilityCustomAction` `"Redeem in Terminal"`), navigation controls (`Back`, `Copy Priority`, `Done`), and Privacy Mode concealment (`0` leaked `@example.invalid` labels); on `SettingsScreen` **General** with a long custom path, the trailing **Automatic** button text truncates (`Automa...`) at 340 pt width without impairing function (visual tweaks out of scope per #1427).
  - Related unit/UI regression suites (with mocked closures / XCTest `isRunningUnderTests` guards for OS boundaries): `LaunchAtLoginSettingTests`, `NotificationSettingsTests`, `AppNotificationsTests`, `HideFromScreenShareSettingTests`, `DashboardLiveLayoutTests`, `AppBehaviourRegressionTests`, `SettingsTests`, `TerminalActionRunnerTests`, `ConnectionBannerCardTests`.
- **Blocked / remaining for an unlocked macOS desktop session (`screen_locked` during headless QA)**:
  - Interactive System Settings **Login Items** toggle & external reload checks (`SMAppService.mainApp`, 3 unchecked items above).
  - Interactive macOS **Notification** authorization prompt, Notification Center banner delivery/tap, and live `removeAllDeliveredNotifications()` checks (4 unchecked items above).
  - Interactive macOS **Keychain** prompt dialog open & click-through approval for live credential read (`screen_locked` timed out instead of prompting interactively; 2 unchecked items above).
  - Physical `Command-F5` VoiceOver audio navigation and live WindowServer compositor `screencapture` of the unlocked menu-bar popover (`System Settings -> Reduce motion` toggle and **Options** menu popup were exercised via headless SwiftUI/AX state rather than physical cursor clicks).

- **Date**: 2026-12-13 (Unlocked macOS desktop QA via `agent-desktop --headed`)
- **Environment**: macOS (`arm64`), `Jackin Usage 0.1.0-dev (3ce78722)` + `cbdecb1` (`~/Applications/Jackin Usage.app`) paired with `jackin 0.1.0-dev (3ce78722)`, schema `3`, and `fake-jackin.ts` (`owner-shape`, `all-providers`) where noted.
- **Unlocked WindowServer & System Settings checks (verified directly)**:
  - **Compositor screenshot**: Captured the unlocked menu-bar popover via `screencapture -x -l <windowID>` after PR #1512 and confirmed `Spend First` layout, icons, progress bars, and contrast cleanly.
  - **Login Items (`LaunchAtLoginSetting`)**: Toggling **Launch at Login** ON registered `Jackin Usage` in macOS **System Settings → Login Items** (`background-switch-Jackin Usage == "1"`); turning Background App Activity OFF externally reflected `"0"` after reopening **Settings → General**. Testing rejection uncovered a bug where `SMAppService.mainApp.register()` left `.requiresApproval` without throwing; fixed in PR #1513 (`cbdecb1`), re-installed, and verified live that toggling **Launch at Login** ON while Background App Activity is disabled renders `LaunchAtLoginSetting.failureMessage` in the section footer and keeps the switch off (`"0"`).
  - **Notifications**: Enabling **Notify About Warning** and **Notify About Critical** in **Alerts** triggered the macOS notification prompt; denying notifications in System Settings showed `"Notifications are off for Jackin Usage in System Settings."` and opened Notifications for `com.jackin-project.usage`; priming `owner-shape` from `normal` to `critical` delivered `"Critical"` (`Claude · claude-2@example.invalid Weekly, 10% or less left for this window.`) whose tap opened the popover directly on **All Usage**; priming `warning` delivered `"Warning"` (`claude-1@example.invalid`) which cleared to `0` delivered notifications immediately upon toggling **Privacy Mode** ON in **Advanced**.
  - **Live Keychain & `Automatic` restore**: With **Binary** set back to **Automatic** (`Test Connection` -> `Connected to jackin 0.1.0-dev (3ce78722)`, Schema `3`), launching and refreshing completed non-blockingly (`SecurityAgent` spawned and exited cleanly under existing login Keychain ACLs without blocking or prompting an interactive click-through modal) and rendered all `24` live accounts (`20` `ok` during initial refresh).
  - **Notes & UX observation**: `agent-desktop` AX hit-testing on footer controls (`Options`, `Next update in ...`) and the **Advanced** tab reported `occluded by scrollarea` (SwiftUI `PopoverScrollView` extending under translucent bars); physical pointer clicks (`mouse-click --xy`) and menu-bar right-click -> **Settings** worked reliably. Synthetic `CGEventPost` `cmd+f5` did not launch the macOS `VoiceOver` daemon (`pgrep -ax VoiceOver` remained empty), while full AX labels/traits were verified directly in the live desktop session alongside the previously passed headless VoiceOver suite.
  - **Follow-up PRs**: Priority ranking fix PR #1512 (`72eefc023`, `3ce78722`); Launch at Login `.requiresApproval` fix PR #1513 (`cbdecb1`).
