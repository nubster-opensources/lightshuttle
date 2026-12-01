//! A volume mapping is never interpolated, so any mapping carrying `${` is
//! refused at validation (#276). Literal mappings stay accepted.

use lightshuttle_manifest::{Manifest, ManifestError};

/// Builds a manifest with a `db` resource and one `svc` resource of `kind`
/// carrying a single volume `mapping`.
fn manifest_with_volume(kind: &str, mapping: &str) -> String {
    let body = match kind {
        "container" => "      image: alpine:3.20\n",
        _ => "      context: .\n",
    };
    format!(
        "project:\n  name: app\nresources:\n  db:\n    container:\n      image: postgres:16\n  svc:\n    {kind}:\n{body}      volumes:\n        - '{mapping}'\n"
    )
}

#[test]
fn rejects_interpolated_volume_on_container_and_dockerfile() {
    for kind in ["container", "dockerfile"] {
        for mapping in [
            "${env.DATA}:/data",
            "${resources.db.host}:/x",
            "./data:${env.TARGET}",
            "${{ x }}:/data",
        ] {
            let yaml = manifest_with_volume(kind, mapping);
            let err = Manifest::parse(&yaml)
                .expect_err(&format!("{kind} volume `{mapping}` must be refused"));
            match err {
                ManifestError::InterpolatedVolume {
                    resource,
                    mapping: reported,
                } => {
                    assert_eq!(resource, "svc", "{kind} `{mapping}`");
                    assert_eq!(reported, mapping, "{kind} `{mapping}`");
                }
                other => panic!("{kind} `{mapping}`: expected InterpolatedVolume, got {other:?}"),
            }
        }
    }
}

#[test]
fn accepts_literal_volumes_on_container_and_dockerfile() {
    for kind in ["container", "dockerfile"] {
        for mapping in [
            "./data:/app",
            "pgdata:/var/lib/data",
            "/var/data:/data",
            r"C:\data:/data",
        ] {
            let yaml = manifest_with_volume(kind, mapping);
            Manifest::parse(&yaml)
                .unwrap_or_else(|e| panic!("{kind} volume `{mapping}` must be accepted: {e:?}"));
        }
    }
}
