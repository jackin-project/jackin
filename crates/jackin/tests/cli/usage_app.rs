// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::OsStr;
    use std::fs::{self, File};
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output, Stdio};
    use std::time::Duration;

    use jackin::{AppLauncher, ExitClass};
    use jackin_core::HostPath;
    use jackin_testkit::{TestResult, World, guard};
    use jackin_usage::export::EXPORT_SCHEMA;
    use rustix::fs::{self as unix_fs, FlockOperation, Mode, OFlags};
    use tempfile::TempDir;
    use tokio_util::sync::CancellationToken;

    use super::super::support::{Failure, Harness, failed, keys, names};

    const BUNDLE_NAME: &str = "Jackin Usage.app";
    const BUNDLE_ID: &str = "com.jackin-project.usage";
    const EXECUTABLE: &str = "JackinUsage";

    struct BundleSpec<'a> {
        name: &'a str,
        bundle_id: &'a str,
        executable: &'a str,
        version: &'a str,
        schema: Option<u32>,
        sign: bool,
    }

    impl<'a> BundleSpec<'a> {
        fn valid(version: &'a str) -> Self {
            Self {
                name: BUNDLE_NAME,
                bundle_id: BUNDLE_ID,
                executable: EXECUTABLE,
                version,
                schema: Some(EXPORT_SCHEMA),
                sign: true,
            }
        }
    }

    fn run_spawned(mut cmd: Command, args: &[&OsStr], label: &str) -> Result<Output, Failure> {
        let output = cmd
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?
            .wait_with_output()?;
        if output.status.success() {
            Ok(output)
        } else {
            Err(format!(
                "{label} failed ({:?}): {}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr)
            )
            .into())
        }
    }

    fn write_plist(bundle: &Path, spec: &BundleSpec<'_>) -> Result<(), Failure> {
        let schema_entry = match spec.schema {
            Some(schema) => {
                format!("\n  <key>JackinUsageSchema</key>\n  <integer>{schema}</integer>")
            }
            None => String::new(),
        };
        let plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n\
<dict>\n\
  <key>CFBundleIdentifier</key>\n\
  <string>{}</string>\n\
  <key>CFBundleExecutable</key>\n\
  <string>{}</string>\n\
  <key>CFBundleShortVersionString</key>\n\
  <string>{}</string>{schema_entry}\n\
</dict>\n\
</plist>\n",
            spec.bundle_id, spec.executable, spec.version
        );
        fs::write(bundle.join("Contents/Info.plist"), plist)?;
        Ok(())
    }

    fn build_bundle(parent: &Path, spec: &BundleSpec<'_>) -> Result<PathBuf, Failure> {
        let bundle = parent.join(spec.name);
        let macos = bundle.join("Contents/MacOS");
        fs::create_dir_all(&macos)?;
        let exec = macos.join(spec.executable);
        fs::write(&exec, "#!/bin/sh\nexit 0\n")?;
        fs::set_permissions(&exec, fs::Permissions::from_mode(0o755))?;
        write_plist(&bundle, spec)?;
        if spec.sign {
            run_spawned(
                Command::new("/usr/bin/codesign"),
                &[
                    OsStr::new("--force"),
                    OsStr::new("--sign"),
                    OsStr::new("-"),
                    bundle.as_os_str(),
                ],
                "codesign",
            )?;
        }
        Ok(bundle)
    }

    fn verify_signature(bundle: &Path) -> Result<(), Failure> {
        run_spawned(
            Command::new("/usr/bin/codesign"),
            &[
                OsStr::new("--verify"),
                OsStr::new("--strict"),
                bundle.as_os_str(),
            ],
            "codesign --verify",
        )?;
        Ok(())
    }

    fn quarantine_output(bundle: &Path) -> Result<String, Failure> {
        let output = Command::new("/usr/bin/xattr")
            .args([
                OsStr::new("-pr"),
                OsStr::new("com.apple.quarantine"),
                bundle.as_os_str(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?
            .wait_with_output()?;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    #[tokio::test]
    async fn install_from_app_bundle_and_rerun_is_idempotent() -> TestResult {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            let src = TempDir::new()?;
            let dst = TempDir::new()?;
            let bundle = build_bundle(src.path(), &BundleSpec::valid("1.2.3"))?;
            let from = bundle.to_string_lossy().into_owned();
            let dir = dst.path().to_string_lossy().into_owned();

            let first = harness
                .run(&["usage", "app", "install", "--from", &from, "--dir", &dir])
                .await?;
            first.ok()?;
            assert!(first.stdout.is_empty(), "{}", first.stdout);
            assert!(
                first.stderr.contains("Installed Jackin Usage 1.2.3"),
                "{}",
                first.stderr
            );
            let installed = dst.path().join(BUNDLE_NAME);
            assert!(installed.join("Contents/Info.plist").is_file());
            assert!(!dst.path().join(".Jackin Usage.install.lock").exists());
            assert_eq!(
                harness.app_launcher.launched_bundle(),
                Some(installed.clone())
            );
            verify_signature(&installed)?;

            harness.app_launcher.clear_launched();
            let second = harness
                .run(&["usage", "app", "install", "--from", &from, "--dir", &dir])
                .await?;
            second.ok()?;
            assert!(second.stdout.is_empty(), "{}", second.stdout);
            assert!(
                second.stderr.contains("already installed"),
                "{}",
                second.stderr
            );
            assert_eq!(
                harness.app_launcher.launched_bundle(),
                Some(installed.clone())
            );
            verify_signature(&installed)?;

            let mut relative = Harness::new(&world);
            let work = TempDir::new()?;
            let work_sub = work.path().join("nested");
            fs::create_dir_all(&work_sub)?;
            build_bundle(&work.path().join("rel-src"), &BundleSpec::valid("1.2.3"))?;
            relative.cwd = HostPath::parse(&work_sub)?;
            let rel_from = "../rel-src/Jackin Usage.app";
            let rel_ran = relative
                .run(&["usage", "app", "install", "--from", rel_from, "--dir", &dir])
                .await?;
            rel_ran.ok()?;
            assert!(
                rel_ran.stderr.contains("already installed"),
                "{}",
                rel_ran.stderr
            );
            assert_eq!(relative.app_launcher.launched_bundle(), Some(installed));
            assert!(!dst.path().join(".Jackin Usage.install.lock").exists());
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn install_from_zip_clears_quarantine_and_recovers_stale_entries() -> TestResult {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            let src = TempDir::new()?;
            let dst = TempDir::new()?;
            let bundle = build_bundle(src.path(), &BundleSpec::valid("1.4.0"))?;
            run_spawned(
                Command::new("/usr/bin/xattr"),
                &[
                    OsStr::new("-w"),
                    OsStr::new("com.apple.quarantine"),
                    OsStr::new("0081;00000000;Safari;"),
                    bundle.as_os_str(),
                ],
                "xattr bundle",
            )?;
            run_spawned(
                Command::new("/usr/bin/xattr"),
                &[
                    OsStr::new("-w"),
                    OsStr::new("com.apple.quarantine"),
                    OsStr::new("0081;00000000;Safari;"),
                    bundle.join("Contents/Info.plist").as_os_str(),
                ],
                "xattr plist",
            )?;
            let zip = src.path().join("jackin-usage.zip");
            run_spawned(
                Command::new("/usr/bin/ditto"),
                &[
                    OsStr::new("-c"),
                    OsStr::new("-k"),
                    OsStr::new("--keepParent"),
                    bundle.as_os_str(),
                    zip.as_os_str(),
                ],
                "ditto zip",
            )?;

            let stale = dst.path().join(".Jackin Usage.installing-999999");
            fs::create_dir_all(&stale)?;
            fs::write(stale.join("leftover"), "stale")?;
            let old = build_bundle(dst.path(), &BundleSpec::valid("0.9.0"))?;
            let previous = dst.path().join(".Jackin Usage.previous");
            fs::rename(&old, &previous)?;

            let from = zip.to_string_lossy().into_owned();
            let dir = dst.path().to_string_lossy().into_owned();
            let ran = harness
                .run(&["usage", "app", "install", "--from", &from, "--dir", &dir])
                .await?;
            ran.ok()?;
            assert!(!stale.exists());
            assert!(!previous.exists());
            let installed = dst.path().join(BUNDLE_NAME);
            assert!(installed.is_dir());
            verify_signature(&installed)?;
            assert!(
                quarantine_output(&installed)?.trim().is_empty(),
                "quarantine attribute remained"
            );

            fs::create_dir_all(previous.join("Contents"))?;
            fs::write(previous.join("Contents/Info.plist"), "leftover")?;
            let settled = harness
                .run(&["usage", "app", "install", "--from", &from, "--dir", &dir])
                .await?;
            settled.ok()?;
            assert!(!previous.exists());
            assert!(installed.is_dir());
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn install_refuses_bad_from_and_invalid_zip_cardinality() -> TestResult {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            let src = TempDir::new()?;
            let dst = TempDir::new()?;
            let dir = dst.path().to_string_lossy().into_owned();

            let missing = src.path().join("missing.app");
            let missing_str = missing.to_string_lossy().into_owned();
            let plain_dir = src.path().join("plain-dir");
            fs::create_dir_all(&plain_dir)?;
            let plain_str = plain_dir.to_string_lossy().into_owned();

            let empty_src = src.path().join("empty-zip-src");
            fs::create_dir_all(&empty_src)?;
            fs::write(empty_src.join("README.txt"), "none")?;
            let empty_zip = src.path().join("empty.zip");
            run_spawned(
                Command::new("/usr/bin/ditto"),
                &[
                    OsStr::new("-c"),
                    OsStr::new("-k"),
                    empty_src.as_os_str(),
                    empty_zip.as_os_str(),
                ],
                "ditto empty zip",
            )?;
            let empty_zip_str = empty_zip.to_string_lossy().into_owned();

            let two_src = src.path().join("two-zip-src");
            build_bundle(&two_src, &BundleSpec::valid("1.0.0"))?;
            build_bundle(
                &two_src,
                &BundleSpec {
                    name: "Other.app",
                    ..BundleSpec::valid("1.0.0")
                },
            )?;
            let two_zip = src.path().join("two.zip");
            run_spawned(
                Command::new("/usr/bin/ditto"),
                &[
                    OsStr::new("-c"),
                    OsStr::new("-k"),
                    two_src.as_os_str(),
                    two_zip.as_os_str(),
                ],
                "ditto two zip",
            )?;
            let two_zip_str = two_zip.to_string_lossy().into_owned();

            for (from, needle) in [
                ("", "--from"),
                (missing_str.as_str(), "--from"),
                (plain_str.as_str(), "--from"),
                (empty_zip_str.as_str(), "exactly one .app"),
                (two_zip_str.as_str(), "exactly one .app"),
            ] {
                let ran = harness
                    .run(&["usage", "app", "install", "--from", from, "--dir", &dir])
                    .await?;
                failed(&ran, ExitClass::Usage, &[needle])?;
            }
            assert!(!dst.path().join(BUNDLE_NAME).exists());
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn install_refuses_wrong_bundle_id_wrong_executable_and_unsigned_bundle() -> TestResult {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            let src = TempDir::new()?;
            let dst = TempDir::new()?;
            let dir = dst.path().to_string_lossy().into_owned();

            let wrong_id = build_bundle(
                &src.path().join("wrong-id"),
                &BundleSpec {
                    bundle_id: "com.example.other",
                    schema: None,
                    ..BundleSpec::valid("1.0.0")
                },
            )?;
            let ran_id = harness
                .run(&[
                    "usage",
                    "app",
                    "install",
                    "--from",
                    &wrong_id.to_string_lossy(),
                    "--dir",
                    &dir,
                ])
                .await?;
            failed(
                &ran_id,
                ExitClass::Usage,
                &["CFBundleIdentifier", "com.example.other"],
            )?;

            let wrong_exe = build_bundle(
                &src.path().join("wrong-exe"),
                &BundleSpec {
                    executable: "OtherBinary",
                    ..BundleSpec::valid("1.0.0")
                },
            )?;
            let ran_exe = harness
                .run(&[
                    "usage",
                    "app",
                    "install",
                    "--from",
                    &wrong_exe.to_string_lossy(),
                    "--dir",
                    &dir,
                ])
                .await?;
            failed(
                &ran_exe,
                ExitClass::Usage,
                &["CFBundleExecutable", "OtherBinary"],
            )?;

            let unsigned = build_bundle(
                &src.path().join("unsigned"),
                &BundleSpec {
                    sign: false,
                    ..BundleSpec::valid("1.0.0")
                },
            )?;
            let ran_unsigned = harness
                .run(&[
                    "usage",
                    "app",
                    "install",
                    "--from",
                    &unsigned.to_string_lossy(),
                    "--dir",
                    &dir,
                ])
                .await?;
            failed(&ran_unsigned, ExitClass::Usage, &["signature"])?;
            assert!(!dst.path().join(BUNDLE_NAME).exists());
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn install_refuses_schema_mismatch_naming_both_numbers() -> TestResult {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            let src = TempDir::new()?;
            let dst = TempDir::new()?;
            let app_schema = EXPORT_SCHEMA + 1;
            let bundle = build_bundle(
                src.path(),
                &BundleSpec {
                    schema: Some(app_schema),
                    ..BundleSpec::valid("1.0.0")
                },
            )?;
            let ran = harness
                .run(&[
                    "usage",
                    "app",
                    "install",
                    "--from",
                    &bundle.to_string_lossy(),
                    "--dir",
                    &dst.path().to_string_lossy(),
                ])
                .await?;
            let app_text = app_schema.to_string();
            let cli_text = EXPORT_SCHEMA.to_string();
            failed(&ran, ExitClass::Failure, &[&app_text, &cli_text])?;
            assert!(!dst.path().join(BUNDLE_NAME).exists());
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn install_refuses_to_overwrite_unrelated_existing_bundle() -> TestResult {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            let src = TempDir::new()?;
            let dst = TempDir::new()?;
            let alien = build_bundle(
                dst.path(),
                &BundleSpec {
                    bundle_id: "com.example.other",
                    ..BundleSpec::valid("9.9.9")
                },
            )?;
            let marker = alien.join("Contents/Resources/keep.txt");
            fs::create_dir_all(marker.parent().ok_or("resources")?)?;
            fs::write(&marker, "keep")?;

            let bundle = build_bundle(src.path(), &BundleSpec::valid("1.0.0"))?;
            let ran = harness
                .run(&[
                    "usage",
                    "app",
                    "install",
                    "--from",
                    &bundle.to_string_lossy(),
                    "--dir",
                    &dst.path().to_string_lossy(),
                ])
                .await?;
            failed(&ran, ExitClass::Failure, &["not Jackin Usage"])?;
            assert_eq!(fs::read_to_string(&marker)?, "keep");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn status_and_status_json_report_absent_matching_mismatched_and_alien() -> TestResult {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            let apps = world.home().as_path().join("Applications");
            let expected_path = apps.join(BUNDLE_NAME).display().to_string();

            let absent_human = harness.run(&["usage", "app", "status"]).await?;
            absent_human.ok()?;
            assert!(absent_human.stdout.contains("installed: no"));
            assert!(absent_human.stdout.contains(&expected_path));

            let absent_json = harness.run(&["usage", "app", "status", "--json"]).await?;
            absent_json.ok()?;
            let absent_val = absent_json.value()?;
            assert_eq!(
                keys(&absent_val)?,
                names(&["expected_schema", "installed", "jackin", "path"])
            );
            assert_eq!(absent_val["installed"], false);
            assert_eq!(absent_val["path"], expected_path);
            assert_eq!(absent_val["expected_schema"], EXPORT_SCHEMA);
            assert!(absent_val["jackin"].is_string() || absent_val["jackin"].is_null());

            let src = TempDir::new()?;
            let bundle = build_bundle(src.path(), &BundleSpec::valid("2.4.0"))?;
            harness
                .run(&[
                    "usage",
                    "app",
                    "install",
                    "--from",
                    &bundle.to_string_lossy(),
                ])
                .await?
                .ok()?;

            let ok_human = harness.run(&["usage", "app", "status"]).await?;
            ok_human.ok()?;
            assert!(ok_human.stdout.contains("version: 2.4.0"));
            assert!(
                ok_human
                    .stdout
                    .contains(&format!("schema: {EXPORT_SCHEMA}"))
            );
            assert!(ok_human.stdout.contains("state: up to date"));
            assert!(ok_human.stdout.contains("jackin:"));

            let ok_json = harness.run(&["usage", "app", "status", "--json"]).await?;
            ok_json.ok()?;
            let ok_val = ok_json.value()?;
            assert_eq!(
                keys(&ok_val)?,
                names(&[
                    "expected_schema",
                    "installed",
                    "jackin",
                    "path",
                    "schema",
                    "up_to_date",
                    "version",
                ])
            );
            assert_eq!(ok_val["installed"], true);
            assert_eq!(ok_val["version"], "2.4.0");
            assert_eq!(ok_val["schema"], EXPORT_SCHEMA);
            assert_eq!(ok_val["expected_schema"], EXPORT_SCHEMA);
            assert_eq!(ok_val["up_to_date"], true);

            let older_schema = EXPORT_SCHEMA - 1;
            write_plist(
                &apps.join(BUNDLE_NAME),
                &BundleSpec {
                    schema: Some(older_schema),
                    ..BundleSpec::valid("2.4.0")
                },
            )?;
            let mismatch_human = harness.run(&["usage", "app", "status"]).await?;
            mismatch_human.ok()?;
            assert!(mismatch_human.stdout.contains(&format!(
                "app expects schema {older_schema}, this jackin emits {EXPORT_SCHEMA}"
            )));
            let mismatch_json = harness.run(&["usage", "app", "status", "--json"]).await?;
            mismatch_json.ok()?;
            let mismatch_val = mismatch_json.value()?;
            assert_eq!(mismatch_val["installed"], true);
            assert_eq!(mismatch_val["schema"], older_schema);
            assert_eq!(mismatch_val["expected_schema"], EXPORT_SCHEMA);
            assert_eq!(mismatch_val["up_to_date"], false);

            write_plist(
                &apps.join(BUNDLE_NAME),
                &BundleSpec {
                    bundle_id: "com.example.other",
                    ..BundleSpec::valid("2.4.0")
                },
            )?;
            let alien_status = harness.run(&["usage", "app", "status", "--json"]).await?;
            failed(&alien_status, ExitClass::Failure, &["not Jackin Usage"])?;
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn open_and_bare_app_launch_installed_bundle_and_refuse_missing_or_alien() -> TestResult {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);

            for args in [&["usage", "app"][..], &["usage", "app", "open"][..]] {
                let missing = harness.run(args).await?;
                failed(
                    &missing,
                    ExitClass::Failure,
                    &["not installed", "jackin usage app install"],
                )?;
                assert_eq!(harness.app_launcher.launched_bundle(), None);
            }

            let src = TempDir::new()?;
            let bundle = build_bundle(src.path(), &BundleSpec::valid("1.0.0"))?;
            harness
                .run(&[
                    "usage",
                    "app",
                    "install",
                    "--from",
                    &bundle.to_string_lossy(),
                ])
                .await?
                .ok()?;

            let installed = world
                .home()
                .as_path()
                .join("Applications")
                .join(BUNDLE_NAME);
            for args in [&["usage", "app", "open"][..], &["usage", "app"][..]] {
                harness.app_launcher.clear_launched();
                let opened = harness.run(args).await?;
                opened.ok()?;
                assert!(opened.stdout.is_empty(), "{}", opened.stdout);
                assert!(opened.stderr.is_empty(), "{}", opened.stderr);
                assert_eq!(
                    harness.app_launcher.launched_bundle(),
                    Some(installed.clone())
                );
            }

            harness.app_launcher.clear_launched();
            harness.app_launcher.set_open_error(Some("desktop error"));
            let launch_failed = harness.run(&["usage", "app", "open"]).await?;
            failed(&launch_failed, ExitClass::Failure, &["desktop error"])?;
            assert_eq!(harness.app_launcher.launched_bundle(), None);
            harness.app_launcher.set_open_error(None);

            write_plist(
                &installed,
                &BundleSpec {
                    bundle_id: "com.example.other",
                    ..BundleSpec::valid("1.0.0")
                },
            )?;
            let alien = harness.run(&["usage", "app", "open"]).await?;
            failed(&alien, ExitClass::Failure, &["not Jackin Usage"])?;
            assert_eq!(harness.app_launcher.launched_bundle(), None);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn app_in_system_applications_is_found_and_opened_but_never_uninstalled() -> TestResult {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            let system = harness.app_launcher.system_applications();
            let user = world.home().as_path().join("Applications");

            let installed = build_bundle(&system, &BundleSpec::valid("3.1.0"))?;
            let installed_text = installed.display().to_string();

            let human = harness.run(&["usage", "app", "status"]).await?;
            human.ok()?;
            assert!(
                human.stdout.contains(&format!("path: {installed_text}")),
                "{}",
                human.stdout
            );
            assert!(human.stdout.contains("version: 3.1.0"), "{}", human.stdout);
            assert!(!human.stdout.contains("installed: no"), "{}", human.stdout);

            let json = harness.run(&["usage", "app", "status", "--json"]).await?;
            json.ok()?;
            let value = json.value()?;
            assert_eq!(value["installed"], true);
            assert_eq!(value["path"], installed_text);
            assert_eq!(value["version"], "3.1.0");

            for args in [&["usage", "app", "open"][..], &["usage", "app"][..]] {
                harness.app_launcher.clear_launched();
                harness.run(args).await?.ok()?;
                assert_eq!(
                    harness.app_launcher.launched_bundle(),
                    Some(installed.clone())
                );
            }

            let refused = harness.run(&["usage", "app", "uninstall"]).await?;
            failed(
                &refused,
                ExitClass::Failure,
                &[&installed_text, "brew uninstall --cask jackin-preview"],
            )?;
            assert!(installed.is_dir());
            assert_eq!(fs::read_dir(&system)?.count(), 1);
            assert!(!user.exists());

            fs::remove_dir_all(&installed)?;
            let after = harness.run(&["usage", "app", "status", "--json"]).await?;
            after.ok()?;
            let after_value = after.value()?;
            assert_eq!(after_value["installed"], false);
            assert_eq!(
                after_value["path"],
                user.join(BUNDLE_NAME).display().to_string()
            );

            let absent = harness.run(&["usage", "app", "uninstall"]).await?;
            absent.ok()?;
            assert!(
                absent.stderr.contains(&user.display().to_string())
                    && absent.stderr.contains(&system.display().to_string()),
                "{}",
                absent.stderr
            );
            harness.app_launcher.clear_launched();
            let missing = harness.run(&["usage", "app", "open"]).await?;
            failed(
                &missing,
                ExitClass::Failure,
                &[
                    "not installed",
                    &user.display().to_string(),
                    &system.display().to_string(),
                ],
            )?;
            assert_eq!(harness.app_launcher.launched_bundle(), None);
            assert_eq!(fs::read_dir(&system)?.count(), 0);
            assert!(!user.exists());

            build_bundle(
                &system,
                &BundleSpec {
                    bundle_id: "com.example.other",
                    ..BundleSpec::valid("9.9.9")
                },
            )?;
            let alien = harness.run(&["usage", "app", "status"]).await?;
            failed(&alien, ExitClass::Failure, &["not Jackin Usage"])?;
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn user_applications_wins_over_system_and_uninstall_spares_the_system_copy() -> TestResult
    {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            let system = harness.app_launcher.system_applications();
            let user = world.home().as_path().join("Applications");
            let system_bundle = build_bundle(&system, &BundleSpec::valid("1.0.0"))?;
            let user_bundle = user.join(BUNDLE_NAME);

            let src = TempDir::new()?;
            let newer = build_bundle(src.path(), &BundleSpec::valid("2.0.0"))?;
            harness
                .run(&[
                    "usage",
                    "app",
                    "install",
                    "--from",
                    &newer.to_string_lossy(),
                ])
                .await?
                .ok()?;
            assert!(user_bundle.is_dir());
            assert_eq!(
                harness.app_launcher.launched_bundle(),
                Some(user_bundle.clone())
            );
            assert!(system_bundle.join("Contents/Info.plist").is_file());

            let status = harness.run(&["usage", "app", "status", "--json"]).await?;
            status.ok()?;
            let value = status.value()?;
            assert_eq!(value["path"], user_bundle.display().to_string());
            assert_eq!(value["version"], "2.0.0");

            harness.app_launcher.clear_launched();
            harness.run(&["usage", "app", "open"]).await?.ok()?;
            assert_eq!(
                harness.app_launcher.launched_bundle(),
                Some(user_bundle.clone())
            );

            let removed = harness.run(&["usage", "app", "uninstall"]).await?;
            removed.ok()?;
            assert!(
                removed
                    .stderr
                    .contains(&format!("Removed {}", user_bundle.display())),
                "{}",
                removed.stderr
            );
            assert!(!user_bundle.exists());
            assert!(system_bundle.join("Contents/Info.plist").is_file());
            assert_eq!(fs::read_dir(&system)?.count(), 1);

            let remaining = harness.run(&["usage", "app", "status", "--json"]).await?;
            remaining.ok()?;
            assert_eq!(
                remaining.value()?["path"],
                system_bundle.display().to_string()
            );

            harness
                .run(&[
                    "usage",
                    "app",
                    "uninstall",
                    "--dir",
                    &system.to_string_lossy(),
                ])
                .await?
                .ok()?;
            assert!(!system_bundle.exists());
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn foreign_bundle_in_user_applications_shadows_a_valid_system_copy() -> TestResult {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            let system = harness.app_launcher.system_applications();
            let user = world.home().as_path().join("Applications");
            build_bundle(&system, &BundleSpec::valid("1.0.0"))?;
            let foreign = build_bundle(
                &user,
                &BundleSpec {
                    bundle_id: "com.example.other",
                    ..BundleSpec::valid("9.9.9")
                },
            )?;

            let status = harness.run(&["usage", "app", "status"]).await?;
            failed(
                &status,
                ExitClass::Failure,
                &["not Jackin Usage", &foreign.display().to_string()],
            )?;
            let open = harness.run(&["usage", "app", "open"]).await?;
            failed(&open, ExitClass::Failure, &["not Jackin Usage"])?;
            assert_eq!(harness.app_launcher.launched_bundle(), None);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn unreadable_system_applications_counts_as_absent() -> TestResult {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            let system = harness.app_launcher.system_applications();
            let user = world.home().as_path().join("Applications");
            fs::create_dir_all(&system)?;
            fs::set_permissions(&system, fs::Permissions::from_mode(0o000))?;
            let status = harness.run(&["usage", "app", "status", "--json"]).await?;
            let open = harness.run(&["usage", "app", "open"]).await?;
            let uninstall = harness.run(&["usage", "app", "uninstall"]).await?;
            fs::set_permissions(&system, fs::Permissions::from_mode(0o755))?;

            status.ok()?;
            let value = status.value()?;
            assert_eq!(value["installed"], false);
            assert_eq!(value["path"], user.join(BUNDLE_NAME).display().to_string());
            failed(&open, ExitClass::Failure, &["not installed"])?;
            uninstall.ok()?;
            assert!(
                uninstall.stderr.contains("not installed"),
                "{}",
                uninstall.stderr
            );
            assert_eq!(fs::read_dir(&system)?.count(), 0);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn uninstall_removes_matching_bundle_is_idempotent_and_spares_unrelated() -> TestResult {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            let src = TempDir::new()?;
            let dst = TempDir::new()?;
            let dir = dst.path().to_string_lossy().into_owned();
            let bundle = build_bundle(src.path(), &BundleSpec::valid("1.0.0"))?;
            harness
                .run(&[
                    "usage",
                    "app",
                    "install",
                    "--from",
                    &bundle.to_string_lossy(),
                    "--dir",
                    &dir,
                ])
                .await?
                .ok()?;

            let installed = dst.path().join(BUNDLE_NAME);
            assert!(installed.exists());

            let removed = harness
                .run(&["usage", "app", "uninstall", "--dir", &dir])
                .await?;
            removed.ok()?;
            assert!(removed.stderr.contains("Removed"), "{}", removed.stderr);
            assert!(!installed.exists());

            let again = harness
                .run(&["usage", "app", "uninstall", "--dir", &dir])
                .await?;
            again.ok()?;
            assert!(again.stderr.contains("not installed"), "{}", again.stderr);

            let alien = build_bundle(
                dst.path(),
                &BundleSpec {
                    bundle_id: "com.example.other",
                    ..BundleSpec::valid("9.9.9")
                },
            )?;
            let marker = alien.join("Contents/Resources/keep.txt");
            fs::create_dir_all(marker.parent().ok_or("resources")?)?;
            fs::write(&marker, "keep")?;

            let refused = harness
                .run(&["usage", "app", "uninstall", "--dir", &dir])
                .await?;
            failed(&refused, ExitClass::Failure, &["left in place"])?;
            assert_eq!(fs::read_to_string(&marker)?, "keep");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn install_with_running_app_honors_restart_timeout_and_cancel() -> TestResult {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            let src = TempDir::new()?;
            let apps = world.home().as_path().join("Applications");
            let installed = apps.join(BUNDLE_NAME);

            let v1 = build_bundle(&src.path().join("v1"), &BundleSpec::valid("1.0.0"))?;
            harness
                .run(&["usage", "app", "install", "--from", &v1.to_string_lossy()])
                .await?
                .ok()?;

            let v2 = build_bundle(&src.path().join("v2"), &BundleSpec::valid("1.1.0"))?;
            harness.app_launcher.set_running(true);
            harness.app_launcher.clear_launched();
            let kept = harness
                .run(&["usage", "app", "install", "--from", &v2.to_string_lossy()])
                .await?;
            kept.ok()?;
            assert!(
                kept.stderr.contains("use --restart to restart it"),
                "{}",
                kept.stderr
            );
            assert!(harness.app_launcher.is_running_state());
            assert_eq!(
                harness.app_launcher.launched_bundle(),
                Some(installed.clone())
            );

            let v3 = build_bundle(&src.path().join("v3"), &BundleSpec::valid("1.2.0"))?;
            harness.app_launcher.set_running(true);
            harness.app_launcher.set_polls_to_exit(2);
            harness.app_launcher.clear_launched();
            let restarted = harness
                .run(&[
                    "usage",
                    "app",
                    "install",
                    "--from",
                    &v3.to_string_lossy(),
                    "--restart",
                ])
                .await?;
            restarted.ok()?;
            assert!(!harness.app_launcher.is_running_state());
            assert_eq!(
                harness.app_launcher.launched_bundle(),
                Some(installed.clone())
            );
            let status_v3 = harness.run(&["usage", "app", "status", "--json"]).await?;
            status_v3.ok()?;
            assert_eq!(status_v3.value()?["version"], "1.2.0");

            harness.app_launcher.set_running(true);
            harness.app_launcher.clear_launched();
            let same_restart = harness
                .run(&[
                    "usage",
                    "app",
                    "install",
                    "--from",
                    &v3.to_string_lossy(),
                    "--restart",
                ])
                .await?;
            same_restart.ok()?;
            assert!(
                same_restart.stderr.contains("already installed"),
                "{}",
                same_restart.stderr
            );
            assert!(!harness.app_launcher.is_running_state());
            assert_eq!(harness.app_launcher.launched_bundle(), Some(installed));

            let v4 = build_bundle(&src.path().join("v4"), &BundleSpec::valid("1.3.0"))?;
            harness.app_launcher.set_running(true);
            harness.app_launcher.set_stays_running();
            harness.app_launcher.clear_launched();
            let timed_out = harness
                .run(&[
                    "usage",
                    "app",
                    "install",
                    "--from",
                    &v4.to_string_lossy(),
                    "--restart",
                ])
                .await?;
            failed(
                &timed_out,
                ExitClass::Failure,
                &["did not stop after SIGTERM"],
            )?;
            assert_eq!(harness.app_launcher.launched_bundle(), None);
            let still_v3 = harness.run(&["usage", "app", "status", "--json"]).await?;
            still_v3.ok()?;
            assert_eq!(still_v3.value()?["version"], "1.2.0");

            let cancel = CancellationToken::new();
            let stopper = cancel.clone();
            let (cancelled, ()) = tokio::join!(
                harness
                    .command(&[
                        "usage",
                        "app",
                        "install",
                        "--from",
                        &v4.to_string_lossy(),
                        "--restart",
                    ])
                    .cancel(cancel)
                    .run(),
                async move {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    stopper.cancel();
                }
            );
            let cancelled = cancelled?;
            assert_eq!(cancelled.exit, ExitClass::Cancelled);
            let still_v3 = harness.run(&["usage", "app", "status", "--json"]).await?;
            still_v3.ok()?;
            assert_eq!(still_v3.value()?["version"], "1.2.0");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn install_serializes_concurrent_runs_and_waits_on_install_lock() -> TestResult {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            let src = TempDir::new()?;
            let dst = TempDir::new()?;
            let dir = dst.path().to_string_lossy().into_owned();
            let v1 = build_bundle(&src.path().join("v1"), &BundleSpec::valid("1.0.0"))?;
            let v2_bundle = build_bundle(&src.path().join("v2"), &BundleSpec::valid("1.0.1"))?;
            let v2_zip = src.path().join("v2.zip");
            run_spawned(
                Command::new("/usr/bin/ditto"),
                &[
                    OsStr::new("-c"),
                    OsStr::new("-k"),
                    OsStr::new("--keepParent"),
                    v2_bundle.as_os_str(),
                    v2_zip.as_os_str(),
                ],
                "ditto zip",
            )?;

            let active = dst.path().join(".Jackin Usage.installing-active");
            fs::create_dir_all(&active)?;
            let marker = active.join("marker.txt");
            fs::write(&marker, "active")?;

            let lock_path = dst.path().join(".Jackin Usage.install.lock");
            let lock_file = File::from(unix_fs::open(
                &lock_path,
                OFlags::CREATE | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )?);
            unix_fs::flock(&lock_file, FlockOperation::NonBlockingLockExclusive)?;

            let cancel = CancellationToken::new();
            let stopper = cancel.clone();
            let (blocked, ()) = tokio::join!(
                harness
                    .command(&[
                        "usage",
                        "app",
                        "install",
                        "--from",
                        &v1.to_string_lossy(),
                        "--dir",
                        &dir,
                    ])
                    .cancel(cancel)
                    .run(),
                async {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    assert!(
                        marker.is_file(),
                        "active staging dir was deleted under lock"
                    );
                    stopper.cancel();
                }
            );
            assert_eq!(blocked?.exit, ExitClass::Cancelled);
            assert!(marker.is_file());
            drop(lock_file);

            let v1_from = v1.to_string_lossy().into_owned();
            let v2_from = v2_zip.to_string_lossy().into_owned();
            let first_args = ["usage", "app", "install", "--from", &v1_from, "--dir", &dir];
            let second_args = ["usage", "app", "install", "--from", &v2_from, "--dir", &dir];
            let (first, second) =
                tokio::join!(harness.run(&first_args), harness.run(&second_args),);
            first?.ok()?;
            second?.ok()?;
            assert!(!active.exists());
            assert!(!lock_path.exists());
            let installed = dst.path().join(BUNDLE_NAME);
            verify_signature(&installed)?;
            for entry in fs::read_dir(dst.path())? {
                let name = entry?.file_name();
                let text = name.to_string_lossy();
                assert!(
                    !text.starts_with(".Jackin Usage."),
                    "leftover installer state {text}"
                );
            }
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn symlinked_contents_and_macos_dirs_are_refused() -> TestResult {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            let src = TempDir::new()?;
            let dst = TempDir::new()?;
            let dir = dst.path().to_string_lossy().into_owned();

            let real = build_bundle(&src.path().join("real"), &BundleSpec::valid("1.0.0"))?;
            let symlink_contents = src.path().join("sym-contents").join(BUNDLE_NAME);
            fs::create_dir_all(&symlink_contents)?;
            symlink(real.join("Contents"), symlink_contents.join("Contents"))?;
            let ran_contents = harness
                .run(&[
                    "usage",
                    "app",
                    "install",
                    "--from",
                    &symlink_contents.to_string_lossy(),
                    "--dir",
                    &dir,
                ])
                .await?;
            failed(&ran_contents, ExitClass::Usage, &["not a Jackin Usage app"])?;

            let symlink_macos = src.path().join("sym-macos").join(BUNDLE_NAME);
            fs::create_dir_all(symlink_macos.join("Contents"))?;
            fs::copy(
                real.join("Contents/Info.plist"),
                symlink_macos.join("Contents/Info.plist"),
            )?;
            symlink(
                real.join("Contents/MacOS"),
                symlink_macos.join("Contents/MacOS"),
            )?;
            let ran_macos = harness
                .run(&[
                    "usage",
                    "app",
                    "install",
                    "--from",
                    &symlink_macos.to_string_lossy(),
                    "--dir",
                    &dir,
                ])
                .await?;
            failed(&ran_macos, ExitClass::Usage, &["not a Jackin Usage app"])?;

            let apps = world.home().as_path().join("Applications");
            fs::create_dir_all(apps.join(BUNDLE_NAME))?;
            symlink(
                real.join("Contents"),
                apps.join(BUNDLE_NAME).join("Contents"),
            )?;
            let bad_status = harness.run(&["usage", "app", "status"]).await?;
            failed(&bad_status, ExitClass::Failure, &["not Jackin Usage"])?;
            let bad_open = harness.run(&["usage", "app", "open"]).await?;
            failed(&bad_open, ExitClass::Failure, &["not Jackin Usage"])?;
            let bad_uninstall = harness.run(&["usage", "app", "uninstall"]).await?;
            failed(&bad_uninstall, ExitClass::Failure, &["left in place"])?;
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn uninstall_settles_interrupted_swap_and_prevents_resurrection() -> TestResult {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            let src = TempDir::new()?;
            let custom = TempDir::new()?;
            let custom_arg = custom.path().to_string_lossy().into_owned();

            let old = build_bundle(&src.path().join("old"), &BundleSpec::valid("1.0.0"))?;
            let new = build_bundle(&src.path().join("new"), &BundleSpec::valid("1.1.0"))?;
            let incompatible = build_bundle(
                &src.path().join("bad"),
                &BundleSpec {
                    schema: Some(EXPORT_SCHEMA + 1),
                    ..BundleSpec::valid("2.0.0")
                },
            )?;

            let staging = custom.path().join(".Jackin Usage.installing-99999");
            fs::create_dir_all(&staging)?;
            fs::write(staging.join("marker"), b"stale")?;
            fs::rename(&old, custom.path().join(".Jackin Usage.previous"))?;

            let removed_custom = harness
                .run(&["usage", "app", "uninstall", "--dir", &custom_arg])
                .await?;
            removed_custom.ok()?;
            assert!(
                removed_custom.stderr.contains("Removed"),
                "stderr={}",
                removed_custom.stderr
            );
            assert_eq!(fs::read_dir(custom.path())?.count(), 0);

            let failed_install = harness
                .run(&[
                    "usage",
                    "app",
                    "install",
                    "--from",
                    &incompatible.to_string_lossy(),
                    "--dir",
                    &custom_arg,
                ])
                .await?;
            failed(
                &failed_install,
                ExitClass::Failure,
                &["app expects schema", "this jackin emits"],
            )?;
            assert_eq!(fs::read_dir(custom.path())?.count(), 0);

            let apps = world.home().as_path().join("Applications");
            fs::create_dir_all(&apps)?;
            let old_home = build_bundle(&src.path().join("old-home"), &BundleSpec::valid("1.0.0"))?;
            fs::rename(&old_home, apps.join(".Jackin Usage.previous"))?;
            fs::rename(&new, apps.join(BUNDLE_NAME))?;

            let removed_home = harness.run(&["usage", "app", "uninstall"]).await?;
            removed_home.ok()?;
            assert_eq!(fs::read_dir(&apps)?.count(), 0);

            let status = harness.run(&["usage", "app", "status", "--json"]).await?;
            status.ok()?;
            assert_eq!(status.value()?["installed"], false);
            Ok(())
        })
        .await
    }

    async fn has_installer_prefix(dir: &Path, prefix: &str) -> bool {
        let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
            return false;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            if entry.file_name().to_string_lossy().starts_with(prefix) {
                return true;
            }
        }
        false
    }

    async fn wait_for_installer_cleanup(dir: &Path) -> bool {
        for _ in 0..200 {
            if !has_installer_prefix(dir, ".Jackin Usage.").await {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    }

    async fn cancel_once_staged(dir: &Path, trigger: CancellationToken) {
        for _ in 0..200 {
            if has_installer_prefix(dir, ".Jackin Usage.installing-").await {
                tokio::time::sleep(Duration::from_millis(80)).await;
                trigger.cancel();
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        trigger.cancel();
    }

    #[tokio::test]
    async fn install_abandonment_keeps_lock_until_work_finishes_and_cleans_up() -> TestResult {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            let src = TempDir::new()?;
            let v1 = build_bundle(&src.path().join("v1"), &BundleSpec::valid("1.0.0"))?;
            let v2 = build_bundle(&src.path().join("v2"), &BundleSpec::valid("2.0.0"))?;
            let apps = world.home().as_path().join("Applications");

            harness
                .run(&["usage", "app", "install", "--from", &v1.to_string_lossy()])
                .await?
                .ok()?;

            harness.app_launcher.set_running(true);
            harness.app_launcher.set_stays_running();
            let abandon = CancellationToken::new();
            let trigger = abandon.clone();
            let (abandoned, ()) = tokio::join!(
                harness
                    .command(&[
                        "usage",
                        "app",
                        "install",
                        "--from",
                        &v2.to_string_lossy(),
                        "--restart",
                    ])
                    .abandon(abandon)
                    .run(),
                cancel_once_staged(&apps, trigger),
            );
            assert_eq!(abandoned?.exit, ExitClass::Cancelled);
            assert!(
                wait_for_installer_cleanup(&apps).await,
                "abandoned install left staging or lock files behind"
            );

            let mid_abandon = CancellationToken::new();
            let mid_trigger = mid_abandon.clone();
            let (mid_result, ()) = tokio::join!(
                harness
                    .command(&[
                        "usage",
                        "app",
                        "install",
                        "--from",
                        &v2.to_string_lossy(),
                        "--restart",
                    ])
                    .abandon(mid_abandon)
                    .run(),
                async {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    mid_trigger.cancel();
                }
            );
            let mid_ran = mid_result?;
            assert!(matches!(mid_ran.exit, ExitClass::Ok | ExitClass::Cancelled));
            assert!(
                wait_for_installer_cleanup(&apps).await,
                "mid-flight abandoned install left staging or lock files behind"
            );

            harness.app_launcher.set_running(false);
            harness
                .run(&["usage", "app", "install", "--from", &v2.to_string_lossy()])
                .await?
                .ok()?;
            verify_signature(&apps.join(BUNDLE_NAME))?;
            let status = harness.run(&["usage", "app", "status", "--json"]).await?;
            status.ok()?;
            assert_eq!(status.value()?["version"], "2.0.0");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn install_cancels_after_preparation_before_swap_leaving_existing_bundle_intact()
    -> TestResult {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            let src = TempDir::new()?;
            let v1 = build_bundle(&src.path().join("v1"), &BundleSpec::valid("1.0.0"))?;
            let v2 = build_bundle(&src.path().join("v2"), &BundleSpec::valid("2.0.0"))?;
            let apps = world.home().as_path().join("Applications");

            harness
                .run(&["usage", "app", "install", "--from", &v1.to_string_lossy()])
                .await?
                .ok()?;
            harness.app_launcher.clear_launched();

            let pre_cancelled = CancellationToken::new();
            pre_cancelled.cancel();
            let pre_outcome = harness
                .command(&["usage", "app", "install", "--from", &v2.to_string_lossy()])
                .cancel(pre_cancelled)
                .run()
                .await?;
            failed(&pre_outcome, ExitClass::Cancelled, &["cancelled"])?;
            assert_eq!(harness.app_launcher.launched_bundle(), None);

            let cancel = CancellationToken::new();
            harness.app_launcher.set_running(false);
            harness.app_launcher.cancel_on_running_check(cancel.clone());
            let post_prep_outcome = harness
                .command(&["usage", "app", "install", "--from", &v2.to_string_lossy()])
                .cancel(cancel)
                .run()
                .await?;
            failed(&post_prep_outcome, ExitClass::Cancelled, &["cancelled"])?;
            assert_eq!(harness.app_launcher.launched_bundle(), None);
            assert!(!has_installer_prefix(&apps, ".Jackin Usage.").await);

            let status = harness.run(&["usage", "app", "status", "--json"]).await?;
            status.ok()?;
            assert_eq!(status.value()?["version"], "1.0.0");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn install_restart_cancelled_during_running_check_skips_send_term() -> TestResult {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            let src = TempDir::new()?;
            let v1 = build_bundle(&src.path().join("v1"), &BundleSpec::valid("1.0.0"))?;
            let v2 = build_bundle(&src.path().join("v2"), &BundleSpec::valid("2.0.0"))?;
            let apps = world.home().as_path().join("Applications");

            harness
                .run(&["usage", "app", "install", "--from", &v1.to_string_lossy()])
                .await?
                .ok()?;
            harness.app_launcher.clear_launched();

            for candidate in [&v2, &v1] {
                let cancel = CancellationToken::new();
                harness.app_launcher.set_running(true);
                harness.app_launcher.cancel_on_running_check(cancel.clone());
                let outcome = harness
                    .command(&[
                        "usage",
                        "app",
                        "install",
                        "--from",
                        &candidate.to_string_lossy(),
                        "--restart",
                    ])
                    .cancel(cancel)
                    .run()
                    .await?;
                failed(&outcome, ExitClass::Cancelled, &["cancelled"])?;
                assert_eq!(harness.app_launcher.term_count(), 0);
                assert_eq!(harness.app_launcher.launched_bundle(), None);
                assert!(!has_installer_prefix(&apps, ".Jackin Usage.").await);
            }

            let status = harness.run(&["usage", "app", "status", "--json"]).await?;
            status.ok()?;
            assert_eq!(status.value()?["version"], "1.0.0");
            Ok(())
        })
        .await
    }

    fn release_test_lock(path: &Path, file: File) {
        drop(fs::remove_file(path));
        drop(file);
    }

    #[tokio::test]
    async fn uninstall_cancelled_during_lock_wait_leaves_installed_bundle_intact() -> TestResult {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            let src = TempDir::new()?;
            let v1 = build_bundle(&src.path().join("v1"), &BundleSpec::valid("1.0.0"))?;
            let apps = world.home().as_path().join("Applications");
            let lock_path = apps.join(".Jackin Usage.install.lock");

            harness
                .run(&["usage", "app", "install", "--from", &v1.to_string_lossy()])
                .await?
                .ok()?;

            for drop_before_cancel in [false, true] {
                let lock_file = File::from(unix_fs::open(
                    &lock_path,
                    OFlags::CREATE | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::RUSR | Mode::WUSR,
                )?);
                unix_fs::flock(&lock_file, FlockOperation::NonBlockingLockExclusive)?;

                let cancel = CancellationToken::new();
                let trigger = cancel.clone();
                let (ran, ()) = tokio::join!(
                    harness
                        .command(&["usage", "app", "uninstall"])
                        .cancel(cancel)
                        .run(),
                    async {
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        if drop_before_cancel {
                            release_test_lock(&lock_path, lock_file);
                            trigger.cancel();
                        } else {
                            trigger.cancel();
                            tokio::time::sleep(Duration::from_millis(40)).await;
                            release_test_lock(&lock_path, lock_file);
                        }
                    }
                );
                failed(&ran?, ExitClass::Cancelled, &["cancelled"])?;
                assert!(apps.join(BUNDLE_NAME).is_dir());
                assert!(wait_for_installer_cleanup(&apps).await);
            }

            let status = harness.run(&["usage", "app", "status", "--json"]).await?;
            status.ok()?;
            assert_eq!(status.value()?["installed"], true);
            assert_eq!(status.value()?["version"], "1.0.0");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn install_handles_unlinked_lock_release_race_and_rejects_hard_linked_lock() -> TestResult
    {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            let src = TempDir::new()?;
            let dst = TempDir::new()?;
            let dir = dst.path().to_string_lossy().into_owned();
            let v1 = build_bundle(&src.path().join("v1"), &BundleSpec::valid("1.0.0"))?;
            let v2 = build_bundle(&src.path().join("v2"), &BundleSpec::valid("2.0.0"))?;
            let lock_path = dst.path().join(".Jackin Usage.install.lock");
            let alias_path = dst.path().join("alias.lock");

            fs::write(&lock_path, b"")?;
            fs::hard_link(&lock_path, &alias_path)?;
            let hard_linked = harness
                .run(&[
                    "usage",
                    "app",
                    "install",
                    "--from",
                    &v1.to_string_lossy(),
                    "--dir",
                    &dir,
                ])
                .await?;
            failed(
                &hard_linked,
                ExitClass::Failure,
                &["must be a regular single-link lock file"],
            )?;
            fs::remove_file(&alias_path)?;
            fs::remove_file(&lock_path)?;

            let v1_from = v1.to_string_lossy().into_owned();
            let v2_from = v2.to_string_lossy().into_owned();
            let a = ["usage", "app", "install", "--from", &v1_from, "--dir", &dir];
            let b = ["usage", "app", "install", "--from", &v2_from, "--dir", &dir];
            let c = ["usage", "app", "install", "--from", &v1_from, "--dir", &dir];
            let d = ["usage", "app", "install", "--from", &v2_from, "--dir", &dir];

            let lock_file = File::from(unix_fs::open(
                &lock_path,
                OFlags::CREATE | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )?);
            unix_fs::flock(&lock_file, FlockOperation::NonBlockingLockExclusive)?;
            let (after_unlink, removed) = tokio::join!(harness.run(&a), async {
                tokio::time::sleep(Duration::from_millis(40)).await;
                let res = fs::remove_file(&lock_path);
                tokio::time::sleep(Duration::from_millis(60)).await;
                drop(lock_file);
                res
            });
            removed?;
            after_unlink?.ok()?;

            let (r1, r2, r3, r4) = tokio::join!(
                Box::pin(harness.run(&a)),
                Box::pin(harness.run(&b)),
                Box::pin(harness.run(&c)),
                Box::pin(harness.run(&d)),
            );
            for ran in [r1, r2, r3, r4] {
                ran?.ok()?;
            }
            verify_signature(&dst.path().join(BUNDLE_NAME))?;
            assert!(!has_installer_prefix(dst.path(), ".Jackin Usage.").await);

            let abandon = CancellationToken::new();
            let trigger = abandon.clone();
            let lock_file = File::from(unix_fs::open(
                &lock_path,
                OFlags::CREATE | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )?);
            unix_fs::flock(&lock_file, FlockOperation::NonBlockingLockExclusive)?;
            let (abandoned, ()) = tokio::join!(harness.command(&a).abandon(abandon).run(), async {
                tokio::time::sleep(Duration::from_millis(40)).await;
                release_test_lock(&lock_path, lock_file);
                trigger.cancel();
            });
            assert!(matches!(
                abandoned?.exit,
                ExitClass::Ok | ExitClass::Cancelled
            ));
            assert!(wait_for_installer_cleanup(dst.path()).await);

            for delay_ms in [0, 1, 3, 8] {
                let abandon = CancellationToken::new();
                let trigger = abandon.clone();
                let (ran, ()) = tokio::join!(harness.command(&a).abandon(abandon).run(), async {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    trigger.cancel();
                });
                assert!(matches!(ran?.exit, ExitClass::Ok | ExitClass::Cancelled));
                assert!(wait_for_installer_cleanup(dst.path()).await);
            }
            Ok(())
        })
        .await
    }
}

#[cfg(not(target_os = "macos"))]
mod non_macos {
    use jackin::ExitClass;
    use jackin_testkit::{TestResult, World, guard};

    use super::super::support::{Harness, failed};

    #[tokio::test]
    async fn off_macos_every_subcommand_fails_with_macos_message() -> TestResult {
        guard(async {
            let world = World::builder().build()?;
            let harness = Harness::new(&world);
            for args in [
                &["usage", "app"][..],
                &["usage", "app", "open"][..],
                &["usage", "app", "status"][..],
                &["usage", "app", "status", "--json"][..],
                &["usage", "app", "install", "--from", "/tmp/Jackin Usage.app"][..],
                &["usage", "app", "uninstall"][..],
            ] {
                let ran = harness.run(args).await?;
                failed(&ran, ExitClass::Failure, &["Jackin Usage is a macOS app"])?;
            }
            assert!(harness.app_launcher.launched_bundle().is_none());
            assert!(!harness.app_launcher.is_running_state());
            Ok(())
        })
        .await
    }
}
