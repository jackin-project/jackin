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
| `schema-4` | `0` | `0` | Rejects schema `4` overview and details payloads with `Update Jackin Usage` before decoding changed account shapes. |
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
5. Click **Test Connection** and verify that **jackin Version** shows `0.1.0 (50a6115a)` and **Schema** shows `3`.
6. To test another scenario while the app runs, edit `FAKE_JACKIN_SCENARIO` in `~/.cache/jackin-qa/fake-jackin`, then click **Next update in …** in the footer or press `Command-R` (both are hidden when `layout.displayGroups.isEmpty`, such as on `exit-4`).
7. To override the scenario from Terminal without editing the script, quit the app and launch `"target/macos/Jackin Usage.app/Contents/MacOS/JackinUsage"` with `FAKE_JACKIN_SCENARIO` exported.
8. When you finish, click **Automatic** next to **Binary** in `JackinSettingsSection` and delete `~/.cache/jackin-qa`.

## Manual verification checklist

Run each check against a bundled `Jackin Usage.app` with `fake-jackin.ts`, then run the Keychain check with **Binary** set back to **Automatic**.

### VoiceOver labels

Turn on VoiceOver with `Command-F5` and navigate every screen and popover.

- [ ] The menu bar strip announces the summary generated by `MenuBarContent.accessibilityText`.
- [ ] The **Priority** tab announces `SectionLabel` headings **Spend First**, **Running Out**, **Needs Attention**, and **Used Up** with header traits, account subtitles, **All Clear**, and **Waiting for Usage** rows.
- [ ] Provider sections on **All Usage** announce **Copy** screenshots for each provider and skip decorative icons and drag grips.
- [ ] Account status captions announce `Refreshing`, error notices, staleness hints, and acquisition tooltips from `AccountHealth.Acquisition`.
- [ ] Metric rows combine label, value, and reset text, announce expiry severity values `a reset expires within 7 days` or `a reset expires within 48 hours`, and expose the `Show details` hint on breakdown and reset rows.
- [ ] The `UsageBreakdownDetail` and `RateLimitResetsDetail` popovers expose the **Top Models** header, combined model rows, reset entry summaries, and the **Redeem in Terminal** custom accessibility action on ready resets.
- [ ] Top bar and footer controls announce **Back**, **Copy Priority**, **Customize Menu Bar** or **Done**, **Options**, and selected tab traits in **Dashboard** (Priority / All Usage) and **Settings**.
- [ ] When you enable **Privacy Mode**, VoiceOver skips concealed account names through `.accessibilityHidden(true)`.

### Reduce Motion

Toggle **Reduce motion** in macOS **System Settings** under **Accessibility** and **Display**.

- [ ] Navigation between **Dashboard**, **Accounts**, and **Settings** swaps pages immediately without horizontal slide or panel height animation.
- [ ] Selection changes in `PopoverTopBar` and `CapsuleSegments` update without transition animation.
- [ ] The `MotionAwareProgressView` indicator renders the static `arrow.triangle.2.circlepath` icon instead of a spinning wheel.
- [ ] Skeleton placeholders, `CopyFeedbackButton`, and empty `UsageBreakdownContent` icons stay static.
- [ ] Detail popovers open through `ReducedMotionPopoverController` without popover scale animation.

### Light and Dark appearance

Switch **Theme** in **Settings** across **System**, **Light**, and **Dark**, and toggle macOS Appearance.

- [ ] The template menu bar strip image stays crisp against light and dark menu bars.
- [ ] The `Theme.panelBody` popover background, card backgrounds, hairline borders, and control fills keep readable contrast.
- [ ] Severity dots, severity text colors, progress tracks, and pace tick marks stay distinct in both appearances.
- [ ] The `UsageBreakdownDetail` and `RateLimitResetsDetail` popovers adapt cleanly in Light and Dark modes.

### 340 pt width with long `@example.invalid` emails

Load the `long-emails-340pt` scenario and switch to **All Usage**.

- [ ] The popover stays fixed at the 340 pt `PanelMetrics.width` limit without horizontal clipping or overflow.
- [ ] Long `@example.invalid` account labels truncate in the middle with ellipses.
- [ ] Plan badges **Enterprise**, **SuperGrok Heavy**, **Google AI Ultra**, and **Pro 200** stay intact on the trailing edge of each captioned row.
- [ ] Accounts without a plan keep their truncated email readable within card margins.

### Login item toggle

Open **Settings** and select the **General** tab.

- [ ] Toggle **Launch at Login** to call `SMAppService.mainApp` through `LaunchAtLoginSetting` and update **Login Items** in macOS **System Settings**.
- [ ] Reopen **Settings** to confirm `launchAtLogin.isEnabled` reflects external changes made in **System Settings**.
- [ ] When macOS rejects registration, the section footer shows `LaunchAtLoginSetting.failureMessage`.

### Notification permission

Open **Settings** and select the **Alerts** tab.

- [ ] Enable a **Notify** toggle for the first time to trigger the macOS notification authorization prompt.
- [ ] When notifications are allowed and a metric crosses **Warning**, **Critical**, **Burning Fast**, or **Use It or Lose It**, macOS delivers a banner whose tap opens the popover on **All Usage**.
- [ ] When notifications are denied in macOS, the footer shows **Notifications are off for Jackin Usage in System Settings.** and opens **System Settings** Notifications for `com.jackin-project.usage`.
- [ ] Enable **Privacy Mode** to clear delivered notifications via `AppNotifications.shared.removeDelivered()`.

### First-run Keychain prompt on first live refresh

Switch **Binary** back to **Automatic** with a real `jackin` CLI binary and configured accounts.

- [ ] Run the first live refresh and confirm the macOS Keychain access dialog opens for `jackin` credential reads without hanging the app.
- [ ] Approve the Keychain dialog to complete the refresh and render account usage.
- [ ] Deny or leave the Keychain dialog unanswered past the read timeout to confirm the Keychain timeout message appears while other accounts and controls stay responsive.

### Settings walk-through across all 4 tabs

Open **Options**, select **Settings**, and verify every control across all four tabs.

- [ ] In **General**, verify **Launch at Login**, **Default Tab** with **Priority** and **All Usage**, **Global Shortcut**, **Theme** with **System**, **Light**, and **Dark**, **Time Format** with **Auto**, **12-hour**, and **24-hour**, **Binary** with **Choose…**, **Reveal**, and **Automatic**, **jackin Version**, **Schema**, **Config Directory**, **Refresh Interval** with **6 min**, **10 min**, **15 min**, and **30 min**, and **Test Connection**.
- [ ] In **Display**, verify **Show Usage As** with **Used** and **Left**, **Reset Times** with **Countdown** and **Exact Time**, **Pace Marks**, **Max Accounts Shown** with **1**, **2**, **3**, **4**, **5**, and **All**, **Show Priority Only**, and **Unify Accounts** for multi-account providers.
- [ ] In **Alerts**, verify **Warning** from `20%` to `70%` left, **Critical** from `5%` to `25%` left, **Spend First** across `6`, `12`, `24`, `48`, and `72 h before deadline`, the **Priority** toggle on **Burning Fast**, and the **Notify** toggles on all four alert rows.
- [ ] In **Advanced**, verify **Privacy Mode** and confirm **Log Level** choices **Error**, **Warning**, **Info**, and **Debug** persist across tab switches.
