//! The title's depth of field, as its programs name it ([`PROGRAMS`]).
//! Nothing here changes what is drawn: the list is what a switch for the
//! effect (issue #446, `LARP_DOF`) would act on, and there is none yet.
//!
//! What the containers the title creates its pipelines with say
//! (`pipeline::created`: the `PS_<name>_<hash>_Wrapped` each holds, and its
//! `PSV0` bindings; build 1.0.2.1). No pass was watched running: the roles
//! are read from the names, and what a register holds from who binds it.
//! One effect in two forms, the same registers in both (`t75`, `t78`, `t84`,
//! `b8` / `b9`; by the names depth, the scene's colour, the lens):
//! - compute: the lens ([`Role::Focus`], [`Role::Lens`]), 8x8 tiles classed
//!   ([`Role::Classify`]) into raw buffers (`u9` to `u11`; [`Role::Args`]
//!   resets the first two), then the prefilter, the blur and the composite
//!   into `u7`, each also binding `u11`; and the title's own
//!   `CS_SkipPrefilterColor` and `CS_SkipComposite`, the second binding a
//!   subset of what `CS_Composite` binds (`b8`, `b9`, `s3`, `t80`, `u7`,
//!   `u11`);
//! - pixel: the same passes as draws ([`Role::Downsample`] first).
//!
//! The temporal resolve has variants for a frame with the effect
//! ([`Role::AwareResolve`]): they are not passes of it and are never to be
//! dropped.
//!
//! What is not known, and why there is no switch:
//! - which form a frame runs (the title creates every permutation and binds
//!   what it needs), and which of the passes a frame without blur runs;
//! - what the composite's target holds when its dispatch is dropped. It is
//!   an output the next pass reads: without the composite it keeps an
//!   earlier frame's content or none. `LARP_SKIP_PIPELINES` drops exactly
//!   so, which makes it the check and not the switch;
//! - whether `CS_SkipComposite` run in `CS_Composite`'s place (its bindings
//!   fit) gives the unblurred picture: `t80` is read by both and its
//!   content at the composite is not established.
//!
//! The check, in game, at a place with visible blur: a diagnostics build
//! with `LARP_RECORD=8bdf6815,0e0a8a26,fc1d3a0b,456f02b5` says which
//! composites run and keeps what each reads and writes (`t80` among it);
//! `LARP_SKIP_PIPELINES=8bdf68156179f2a0` (or the pixel composites) then
//! shows what the dropped pass leaves behind.

/// What a program of the effect does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The autofocus: the scene's depth reduced to a focus distance.
    Focus,
    /// The lens parameters the other passes read.
    Lens,
    /// Depth, or colour with the circle of confusion, at the blur's size.
    Downsample,
    /// Tiles classed for the passes after it.
    Classify,
    /// The reset of the buffers the classing fills.
    Args,
    Prefilter,
    /// By its name, what runs where the prefilter is skipped.
    SkipPrefilter,
    Blur,
    /// The blur put over the scene's colour.
    Composite,
    /// By its name, what runs where the composite is skipped.
    SkipComposite,
    /// The temporal resolve of a frame with the effect: not a pass of it.
    AwareResolve,
}

/// A program of the effect: the first 16 digits of its container's hash
/// (as the layer prints it), its stage as the layer names it, and the
/// title's name for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Program {
    pub hash: &'static str,
    pub stage: &'static str,
    pub name: &'static str,
    pub role: Role,
}

const fn p(hash: &'static str, name: &'static str, role: Role) -> Program {
    let stage = match name.as_bytes()[0] {
        b'C' => "compute",
        _ => "pixel",
    };
    Program { hash, stage, name, role }
}

/// The programs of build 1.0.2.1, in the order the title creates them.
pub const PROGRAMS: &[Program] = &[
    p("4996d173208d83eb", "CS_AutofocusSceneDepthScanInitialReduction_cac01a67", Role::Focus),
    p("c3ed1564a33b2649", "CS_AutofocusSceneDepthScanFinalReduction_a00a21f4", Role::Focus),
    p("2bfdc19dc1f25b3a", "CS_ComputeLensParameters_42442947", Role::Lens),
    p("317f9d22d946ff2e", "CS_TileClassificationDownsample8x8_3a39267b", Role::Classify),
    p("291822a279c07067", "CS_DOF2TileClassificationDownsample8x8_3a39267b", Role::Classify),
    p("6aa0d2e1c65940f3", "CS_TileClassificationDownsample3x3_202d41a7", Role::Classify),
    p("2b17036bf3a1d615", "CS_TileClassificationNeighborhood3x3_f310e022", Role::Classify),
    p(
        "f83f0ca30c60c3ac",
        "CS_TileClassificationNeighborhood3x3WithLookingGlassMask_f310e022",
        Role::Classify,
    ),
    p("f8a6133bfedc5759", "CS_TileClassificationNeighborhoodBoundary_38d976c4", Role::Classify),
    p("625d0224090f4914", "CS_PrefilterColor_ff3b9f16", Role::Prefilter),
    p(
        "445c61b3089eb8f0",
        "CS_TileClassificationNeighborhoodBoundaryWithLookingGlassMask_38d976c4",
        Role::Classify,
    ),
    p("44fdeb707f882b7d", "CS_PrefilterBoundaryColor_2f0c1193", Role::Prefilter),
    p("eeed5064d5ad1c77", "CS_PrefilterColorFullRes_ff3b9f16", Role::Prefilter),
    p("2d6aa72e59ad512f", "CS_PrefilterBoundaryColorFullRes_2f0c1193", Role::Prefilter),
    p("3e899614f7e93280", "CS_SkipPrefilterColor_396b0e7d", Role::SkipPrefilter),
    p("71a05a51672e23a0", "CS_SimpleMainBlur_84889d4c", Role::Blur),
    p("03c01507703d7449", "CS_MainBlur_446b3af2", Role::Blur),
    p("0e0a8a266fe79a4a", "CS_SkipComposite_a818a0ae", Role::SkipComposite),
    p("e080e6a7cfb63a5b", "CS_ResetIndirectArgsBuffer_6615455a", Role::Args),
    p("8bdf68156179f2a0", "CS_Composite_19260497", Role::Composite),
    p("83d6b67393c1aa6d", "CS_SceneColorTemporalResolveDOFAware_ecd3fb1f", Role::AwareResolve),
    p(
        "857144d087e8dbcb",
        "CS_SceneColorTemporalResolveWithLumaDOFAware_ecd3fb1f",
        Role::AwareResolve,
    ),
    p(
        "c89f7bd38af4f529",
        "CS_SceneColorTemporalResolveDualOutputDOFAware_ecd3fb1f",
        Role::AwareResolve,
    ),
    p(
        "b2b1ea29bc3987db",
        "CS_SceneColorTemporalResolveDualOutputWithLumaDOFAware_ecd3fb1f",
        Role::AwareResolve,
    ),
    p("2d4c9dc7640457e3", "PS_DownsampleDepth_03f5dec9", Role::Downsample),
    p("121bc9395ebef4c4", "PS_CopyDepth_03f5dec9", Role::Downsample),
    p("f987c56098b9faff", "PS_DownsampleColorAndCoC_2b2010b8", Role::Downsample),
    p("4786c6423491f17d", "PS_CopyColorAndCoC_c03c8b08", Role::Downsample),
    p("1dca253e4b0cc674", "PS_ClassificationTileDownsampleHorizontal_1ee0b30c", Role::Classify),
    p("6fb761d66618176d", "PS_ClassificationTileDownsampleVertical_48d51892", Role::Classify),
    p("d3a69677311a5eae", "PS_ClassificationTileNeighborhood_48d51892", Role::Classify),
    p("517d613c209f134e", "PS_PrefilterColor_dc42531a", Role::Prefilter),
    p("fa656998b7943391", "PS_PrefilterColorFullRes_dc42531a", Role::Prefilter),
    p("b8f550455b003db7", "PS_MainBlur_63780026", Role::Blur),
    p("fc1d3a0b71275bae", "PS_Composite_1c84c9be", Role::Composite),
    p("456f02b52910aabc", "PS_CompositeIndirectDrawBlend_b2bfd10d", Role::Composite),
];

/// The effect's program with this hash (16 lower-case hex digits), if it
/// is one.
pub fn program(hash: &str) -> Option<&'static Program> {
    PROGRAMS.iter().find(|p| p.hash == hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_program_is_listed_once_by_a_hash_the_layer_prints() {
        for (i, p) in PROGRAMS.iter().enumerate() {
            let hex = p.hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
            assert!(p.hash.len() == 16 && hex, "{}", p.name);
            let twice = PROGRAMS[..i].iter().any(|q| q.hash == p.hash || q.name == p.name);
            assert!(!twice, "{}", p.name);
            assert_eq!(program(p.hash), Some(p));
        }
    }

    #[test]
    fn the_stage_is_the_one_the_titles_name_begins_with() {
        for p in PROGRAMS {
            let stage = if p.name.starts_with("CS_") {
                "compute"
            } else if p.name.starts_with("PS_") {
                "pixel"
            } else {
                panic!("{}: neither a compute nor a pixel program", p.name)
            };
            assert_eq!(p.stage, stage, "{}", p.name);
        }
    }

    /// The stand-ins exist for the compute form alone, one each, beside one
    /// composite: what a switch would put in whose place.
    #[test]
    fn the_compute_form_has_one_composite_and_the_titles_two_stand_ins() {
        let of = |role: Role| -> Vec<&'static str> {
            let compute = PROGRAMS.iter().filter(|p| p.role == role && p.stage == "compute");
            compute.map(|p| p.hash).collect()
        };
        assert_eq!(of(Role::Composite), ["8bdf68156179f2a0"]);
        assert_eq!(of(Role::SkipComposite), ["0e0a8a266fe79a4a"]);
        assert_eq!(of(Role::SkipPrefilter), ["3e899614f7e93280"]);
        for p in PROGRAMS {
            if matches!(p.role, Role::SkipComposite | Role::SkipPrefilter) {
                assert_eq!(p.stage, "compute", "{}", p.name);
            }
        }
    }

    /// The picture's own composite (`PS_Composite_97148495`, which the layer
    /// replaces) shares a name with the effect's and is not one of its
    /// passes; nor is any program the layer replaces.
    #[test]
    fn other_programs_are_not_the_effects() {
        assert_eq!(program("7c649c422f6208e4"), None);
        assert_eq!(program("a1bf269d5b19f025"), None);
        assert_eq!(program("8BDF68156179F2A0"), None);
        assert_eq!(program(""), None);
    }
}
