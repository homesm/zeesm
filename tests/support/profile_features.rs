use super::*;

#[tokio::test]
async fn profile_feature_predicates_gate_prepared_plans_and_control_across_restart() {
    for (flags, matched) in [(Some("8"), true), (Some("16"), false), (None, false)] {
        let extra = flags
            .map(|flags| vec!["--color-capabilities", flags])
            .unwrap_or_default();
        let mut world = World::start_extra(false, 0, 2, 0, false, &extra).await;
        let profile = include_str!("../../profiles/standard-on-off.toml")
            .replace("standard.on_off", "fixture.feature-gated")
            .replace("input_clusters = [6]", "input_clusters = [6, 768]\nmanufacturer = \"zeesm emulator\"\nmodel = \"Emulated switch\"");
        let profile = format!(
            "{profile}\n[[matches.attributes]]\ncluster=768\nattribute=16394\ndata_type=25\nmask=8\nequals=8\n"
        );
        let source = world.dir.path().join("profiles");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("feature.toml"), profile).unwrap();
        for name in ["on-off", "temperature"] {
            std::fs::copy(
                format!("profiles/standard-{name}.toml"),
                source.join(format!("{name}.toml")),
            )
            .unwrap();
        }
        let catalog = world.dir.path().join("catalog.cbor");
        assert!(
            Command::new(env!("CARGO_BIN_EXE_zeesm"))
                .args(["catalog-compile", "--source"])
                .arg(&source)
                .arg("--output")
                .arg(&catalog)
                .status()
                .unwrap()
                .success()
        );
        let original = std::fs::read_to_string(&world.config).unwrap();
        std::fs::write(
            &world.config,
            format!(
                "development_catalog={:?}\n{original}",
                catalog.to_string_lossy()
            ),
        )
        .unwrap();
        world.restart().await;
        let resources = world.get("/api/v1/resources").await;
        let resource = resources["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["model"] == "Emulated switch")
            .unwrap();
        assert_eq!(
            resource["profile_id"],
            if matched {
                "fixture.feature-gated"
            } else if flags.is_some() {
                // The unmatched color cluster is exposed through its generic capability.
                "standard.composite"
            } else {
                "standard.on_off"
            }
        );
        let id = resource["id"].as_str().unwrap();
        let component = resource["components"][0]["id"].as_str().unwrap();
        let interview = world
            .get(&format!("/api/v1/resources/{id}/interview"))
            .await;
        assert_eq!(
            interview["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["id"] == "fixture.feature-gated"),
            matched
        );
        assert_eq!(
            execute(
                &world,
                "component",
                component,
                "switch.set",
                json!({"on":true})
            )
            .await["status"],
            "succeeded"
        );
        world.restart().await;
        assert_eq!(
            world.get(&format!("/api/v1/resources/{id}")).await["components"],
            resource["components"]
        );
        assert_eq!(
            world
                .get(&format!("/api/v1/resources/{id}/interview"))
                .await["descriptor"],
            interview["descriptor"]
        );
        if !matched {
            let mut assign = request(
                "resource",
                id,
                "profile.assign",
                json!({"profile_id":"fixture.feature-gated"}),
            );
            assign["expected_revision"] =
                world.get(&format!("/api/v1/resources/{id}")).await["revision"].clone();
            assert_eq!(world.submit(&assign).await.status(), 422);
        }
    }
}

#[test]
fn feature_predicates_reject_invalid_masks_types_duplicates_and_foreign_endpoints() {
    use zeesm::{profiles::*, radio::*};
    let mut profile = Profile::parse(include_str!("../../profiles/standard-on-off.toml")).unwrap();
    profile.matches[0].input_clusters.push(0x0300);
    profile.matches[0].attributes.push(AttributePredicate {
        cluster: 0x0300,
        attribute: 0x400a,
        data_type: 0x19,
        mask: 8,
        equals: 8,
    });
    let mut descriptor: Descriptor = serde_json::from_value(json!({"ieee":"0x00124b0000000001","manufacturer":"Test","model":"Test","endpoint":1,"clusters":[6,768],"profile_id":260,"additional_endpoints":[{"id":2,"input_clusters":[768]}],"interview_attributes":[{"endpoint":1,"cluster":768,"attribute":16394,"data_type":25,"value":25}]})).unwrap();
    assert!(
        Catalog::new(vec![profile.clone()])
            .unwrap()
            .resolve(&descriptor)
            .unwrap()
            .is_some()
    );
    descriptor.interview_attributes[0].endpoint = 2;
    assert!(
        Catalog::new(vec![profile.clone()])
            .unwrap()
            .resolve(&descriptor)
            .unwrap()
            .is_none_or(|plan| plan.profile.id != profile.id)
    );
    descriptor.interview_attributes[0].endpoint = 1;
    descriptor.interview_attributes[0].data_type = 0x21;
    assert!(
        Catalog::new(vec![profile.clone()])
            .unwrap()
            .resolve(&descriptor)
            .unwrap()
            .is_none_or(|plan| plan.profile.id != profile.id)
    );
    for (mask, equals, data_type) in [(0, 0, 0x19), (8, 16, 0x19), (65536, 0, 0x19), (8, 8, 0x29)] {
        let mut invalid = profile.clone();
        let p = &mut invalid.matches[0].attributes[0];
        p.mask = mask;
        p.equals = equals;
        p.data_type = data_type;
        assert!(invalid.validate().is_err());
    }
    let mut duplicate = profile.clone();
    duplicate.matches[0]
        .attributes
        .push(profile.matches[0].attributes[0].clone());
    assert!(duplicate.validate().is_err());
    let repeated = descriptor.interview_attributes[0].clone();
    descriptor.interview_attributes.push(repeated);
    assert!(!descriptor.validate());
    descriptor.interview_attributes.pop();
    descriptor.interview_attributes[0].value = 65536;
    assert!(!descriptor.validate());
}
