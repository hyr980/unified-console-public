use console_garden::retarget::{retarget_bvh_to_rot_track, RetargetConfig};

// SOMA77 has a metacarpal before each non-thumb proximal phalanx.
// Unity calls the three thumb slots Proximal, Intermediate and Distal.
#[test]
fn isolated_digit_and_toe_rotations_reach_only_the_intended_slot() {
    let json = include_str!("../retarget.json");
    assert_eq!(json, include_str!("../../retarget.json"));
    let config = RetargetConfig::from_json(json).unwrap();
    let mut pairs = Vec::new();
    for side in ["Left", "Right"] {
        pairs.push((format!("{side}ToeBase"), format!("{side}Toes")));
        for (source, target, start) in [
            ("Thumb", "Thumb", 1),
            ("Index", "Index", 2),
            ("Middle", "Middle", 2),
            ("Ring", "Ring", 2),
            ("Pinky", "Little", 2),
        ] {
            for (i, segment) in ["Proximal", "Intermediate", "Distal"].iter().enumerate() {
                pairs.push((
                    format!("{side}Hand{source}{}", start + i),
                    format!("{side}{target}{segment}"),
                ));
            }
        }
    }
    for (id, n) in [("fish", 52), ("codex", 51), ("antigravity", 51)] {
        let spec = config.for_character(id).unwrap();
        assert_eq!(spec.joint_map.len(), n);
        let mut bvh = String::from(
            "HIERARCHY\nROOT Root { OFFSET 0 0 0 CHANNELS 3 Xrotation Yrotation Zrotation\n",
        );
        for (name, _) in &spec.joint_map {
            bvh.push_str(&format!("JOINT {name} {{ OFFSET 0 1 0 CHANNELS 3 Xrotation Yrotation Zrotation End Site {{ OFFSET 0 1 0 }} }}\n"));
        }
        bvh.push_str("}\nMOTION\nFrames: 33\nFrame Time: 0.0333333\n");
        for frame in 0..=pairs.len() {
            bvh.push_str("0 0 0 ");
            for (src, _) in &spec.joint_map {
                let active = frame > 0 && pairs[frame - 1].0 == *src;
                bvh.push_str(if active { "30 0 0 " } else { "0 0 0 " });
            }
            bvh.push('\n');
        }
        let track = retarget_bvh_to_rot_track(bvh.as_bytes(), spec).unwrap();
        let data = &track.bytes[track.data_offset..];
        let read = |f: usize, j: usize, k: usize| {
            let off = (f * n + j) * 16 + k * 4;
            f32::from_le_bytes(data[off..off + 4].try_into().unwrap())
        };
        for (i, (_, target)) in pairs.iter().enumerate() {
            assert!(spec.joint_map.iter().any(|(_, t)| t == target));
            for (j, (_, t)) in spec.joint_map.iter().enumerate() {
                let dot: f32 = (0..4).map(|k| read(0, j, k) * read(i + 1, j, k)).sum();
                let expected = if t == target {
                    15f32.to_radians().cos()
                } else {
                    1.0
                };
                assert!((dot.abs() - expected).abs() < 1e-5, "{id} {target} -> {t}");
            }
        }
    }
}
