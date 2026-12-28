use super::{quat_conjugate, quat_mul, Bvh, Quat, IDENTITY};

#[derive(Clone, Copy)]
pub enum HandContact {
    Clap,
    Hips,
}

impl HandContact {
    pub fn from_prompt(prompt: &str) -> Option<Self> {
        let prompt = prompt.to_ascii_lowercase();
        let words: Vec<_> = prompt
            .split(|c: char| !c.is_ascii_alphabetic())
            .filter(|word| !word.is_empty())
            .collect();
        match words.as_slice() {
            ["a", "person", "clap" | "claps" | "clapping", rest @ ..]
                if !rest
                    .iter()
                    .any(|word| matches!(*word, "above" | "overhead" | "behind")) =>
            {
                Some(Self::Clap)
            }
            ["a", "person", verb, rest @ ..]
                if matches!(*verb, "puts" | "places" | "rests" | "stands" | "holds")
                    && [
                        "hands on hips",
                        "hands on their hips",
                        "hands on her hips",
                        "hands on his hips",
                    ]
                    .iter()
                    .any(|phrase| rest.join(" ").contains(phrase)) =>
            {
                Some(Self::Hips)
            }
            _ => None,
        }
    }
}

type Point = [f64; 3];

fn add(a: Point, b: Point) -> Point {
    std::array::from_fn(|i| a[i] + b[i])
}
fn sub(a: Point, b: Point) -> Point {
    std::array::from_fn(|i| a[i] - b[i])
}
fn mul(a: Point, s: f64) -> Point {
    a.map(|v| v * s)
}
fn length(a: Point) -> f64 {
    a.iter().map(|v| v * v).sum::<f64>().sqrt()
}

fn rotate(q: Quat, [x, y, z]: Point) -> Point {
    let [x, y, z, _] = quat_mul(quat_mul(q, [x, y, z, 0.0]), quat_conjugate(q));
    [x, y, z]
}

pub(super) struct Sampler {
    mode: HandContact,
    hands: [(usize, usize); 2],
    hips: [usize; 2],
    arm_length: f64,
    positions: Vec<Point>,
    rotations: Vec<Quat>,
    weights: Vec<u8>,
}

impl Sampler {
    pub(super) fn new(mode: HandContact, src: &Bvh, map: &[(String, String)]) -> Option<Self> {
        if ![
            "LeftUpperArm",
            "LeftLowerArm",
            "LeftHand",
            "RightUpperArm",
            "RightLowerArm",
            "RightHand",
        ]
        .iter()
        .all(|name| map.iter().any(|(_, to)| to == name))
        {
            return None;
        }
        let arm_length = length(src.joints[src.index_of("LeftForeArm")?].offset)
            + length(src.joints[src.index_of("LeftHand")?].offset);
        if arm_length <= 1e-6 {
            return None;
        }
        Some(Self {
            mode,
            hands: [
                (src.index_of("LeftHand")?, src.index_of("LeftHandEnd")?),
                (src.index_of("RightHand")?, src.index_of("RightHandEnd")?),
            ],
            hips: [src.index_of("LeftUpLeg")?, src.index_of("RightUpLeg")?],
            arm_length,
            positions: vec![[0.0; 3]; src.joints.len()],
            rotations: vec![IDENTITY; src.joints.len()],
            weights: Vec::with_capacity(2 * src.frame_count()),
        })
    }

    pub(super) fn push_frame(&mut self, src: &Bvh, local_rotations: &[Quat]) {
        // All distances are between parts of the body. Root translation is immaterial.
        for (i, joint) in src.joints.iter().enumerate() {
            if let Ok(parent) = usize::try_from(joint.parent) {
                let parent_rot = self.rotations[parent];
                self.positions[i] = add(self.positions[parent], rotate(parent_rot, joint.offset));
                self.rotations[i] = quat_mul(parent_rot, local_rotations[i]);
            } else {
                self.rotations[i] = local_rotations[i];
            }
        }
        let palms = self
            .hands
            .map(|(hand, end)| mul(add(self.positions[hand], self.positions[end]), 0.5));
        let weights = match self.mode {
            HandContact::Clap => {
                let gap = length(sub(palms[0], palms[1])) / self.arm_length;
                [weight(gap, 0.19, 0.34); 2]
            }
            HandContact::Hips => {
                let midpoint = mul(
                    add(self.positions[self.hips[0]], self.positions[self.hips[1]]),
                    0.5,
                );
                std::array::from_fn(|hand| {
                    let hip = self.positions[self.hips[hand]];
                    let anchor = add(
                        hip,
                        add(
                            mul(sub(hip, midpoint), 0.35),
                            rotate(self.rotations[0], [0.0, self.arm_length * 0.14, 0.0]),
                        ),
                    );
                    let gap = length(sub(palms[hand], anchor)) / self.arm_length;
                    weight(gap, 0.16, 0.34)
                })
            }
        };
        self.weights.extend(weights);
    }

    pub(super) fn finish(self) -> Option<serde_json::Value> {
        if self.weights.iter().all(|&weight| weight == 0) {
            return None;
        }
        let kind = match self.mode {
            HandContact::Clap => "clap",
            HandContact::Hips => "hips",
        };
        Some(serde_json::json!({ "kind": kind, "weights": self.weights }))
    }
}

fn weight(distance: f64, full: f64, zero: f64) -> u8 {
    let t = ((zero - distance) / (zero - full)).clamp(0.0, 1.0);
    (100.0 * t * t * (3.0 - 2.0 * t)).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::retarget::{axis_quat, Joint};

    #[test]
    fn hips_weight_activates_only_for_the_hand_near_its_hip() {
        let joints = [
            ("Hips", -1, [0.0, 0.0, 0.0]),
            ("LeftUpLeg", 0, [0.085, 0.0, 0.0]),
            ("RightUpLeg", 0, [-0.085, 0.0, 0.0]),
            ("LeftArm", 0, [0.125, 0.36, 0.0]),
            ("LeftForeArm", 3, [0.14, 0.0, 0.0]),
            ("LeftHand", 4, [0.14, 0.0, 0.0]),
            ("LeftHandEnd", 5, [0.06, 0.0, 0.0]),
            ("RightArm", 0, [-0.125, 0.36, 0.0]),
            ("RightForeArm", 7, [-0.14, 0.0, 0.0]),
            ("RightHand", 8, [-0.14, 0.0, 0.0]),
            ("RightHandEnd", 9, [-0.06, 0.0, 0.0]),
        ];
        let bvh = Bvh {
            joints: joints
                .iter()
                .enumerate()
                .map(|(index, (name, parent, offset))| Joint {
                    name: (*name).into(),
                    parent: *parent,
                    offset: *offset,
                    channels: Vec::new(),
                    index,
                })
                .collect(),
            frames: vec![vec![]; 2],
            frame_time: 0.05,
        };
        let map = [
            ("LeftArm", "LeftUpperArm"),
            ("LeftForeArm", "LeftLowerArm"),
            ("LeftHand", "LeftHand"),
            ("RightArm", "RightUpperArm"),
            ("RightForeArm", "RightLowerArm"),
            ("RightHand", "RightHand"),
        ]
        .into_iter()
        .map(|(from, to)| (from.into(), to.into()))
        .collect::<Vec<_>>();
        let mut sampler = Sampler::new(HandContact::Hips, &bvh, &map).unwrap();
        let mut rotations = [IDENTITY; 11];
        sampler.push_frame(&bvh, &rotations);
        rotations[3] = axis_quat("Z", -90.0);
        sampler.push_frame(&bvh, &rotations);
        assert_eq!(
            sampler.finish().unwrap()["weights"],
            serde_json::json!([0, 0, 100, 0])
        );
    }
}
