// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::OsStr;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output, Stdio};

    use jackin::ExitClass;
    use jackin_core::HostPath;
    use jackin_testkit::{TestResult, World, guard};
    use jackin_usage::export::EXPORT_SCHEMA;
    use tempfile::TempDir;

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
            verify_signature(&installed)?;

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

            for args in [&["usage", "app", "open"][..], &["usage", "app"][..]] {
                let opened = harness.run(args).await?;
                opened.ok()?;
                assert!(opened.stdout.is_empty(), "{}", opened.stdout);
                assert!(opened.stderr.is_empty(), "{}", opened.stderr);
            }

            let installed = world
                .home()
                .as_path()
                .join("Applications")
                .join(BUNDLE_NAME);
            write_plist(
                &installed,
                &BundleSpec {
                    bundle_id: "com.example.other",
                    ..BundleSpec::valid("1.0.0")
                },
            )?;
            let alien = harness.run(&["usage", "app", "open"]).await?;
            failed(&alien, ExitClass::Failure, &["not Jackin Usage"])?;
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
}

#[cfg(not(target_os = "macos"))]
mod non_macos {
    use jackin::ExitClass;
    use jackin_core::HostPath;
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
            Ok(())
        })
        .await
    }
}
