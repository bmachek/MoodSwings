//! The material buildings are drawn with.
//!
//! A [`StandardMaterial`] extended with one thing: a scanned wall grain sampled
//! in world space rather than in the mesh's UV. See `assets/shaders/facade.wesl`
//! for why — briefly, the painted facade texture has to cover a whole building
//! face to place the windows, and at that coverage there is nowhere near enough
//! resolution left for the material to read as concrete or brick.
//!
//! Sampling the grain in world space means its scale is a property of the world
//! instead of the building, so a two-storey house and a forty-storey tower can
//! share one material. Without that the material count picks up a size bucket
//! dimension, and the city's twenty-odd draw calls become several hundred.
//!
//! The extension shades in both pipelines. Screen-space reflections read a
//! g-buffer and so require the deferred path, and a material that only
//! implemented the forward one would quietly write walls into that g-buffer
//! without their grain.

use bevy::pbr::{ExtendedMaterial, MaterialExtension};
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, ShaderType};
use bevy::shader::{Shader, ShaderRef};

use super::citygen::PALETTE_SIZE;
use super::material::{MaterialLibrary, set};
use super::texture::{FacadeClass, Pane};

const SHADER: &str = "shaders/facade.wesl";

/// Metres of wall covered by one repeat of the grain.
///
/// Roughly the size the sets were photographed at. Stretching them buys a
/// slower repeat at the cost of the detail that is the entire reason they are
/// here.
const GRAIN_TILE: f32 = 2.2;
/// How hard the scanned normal tilts the wall, before a set's own `trust`.
const GRAIN_RELIEF: f32 = 0.90;

/// How many colours `FacadeSettings::paint` holds: eight groups of six. The
/// shader declares the same number.
pub const PAINT_SLOTS: usize = 8 * PALETTE_SIZE as usize;

/// Field order is the shader's, not one chosen for reading: `assets/shaders/
/// facade.wesl` declares the same struct, and a uniform is laid out by
/// declaration order under WGSL's alignment rules. The two vectors lead
/// because they align to sixteen bytes and would otherwise each open a hole.
#[derive(Clone, Copy, Debug, ShaderType, Reflect)]
pub struct FacadeSettings {
    /// Where the glass sits inside one cell above the ground floor, as
    /// fractions of that cell: `(u0, u1, v0, v1)`. The shader needs it to know
    /// where one window ends and the wall beside it starts — see `glaze`.
    pub pane: Vec4,
    /// The same for the ground storey, which is a shopfront in most classes
    /// and therefore a different rectangle.
    pub ground: Vec4,
    /// How each palette slot wears the grain: `(tile, strength, relief, swap)`.
    ///
    /// A strength of 0 leaves the painted wall alone; 1 lets the scan swing the
    /// wall's colour by its own full contrast. Above that it over-swings —
    /// darker than anything in the photograph, and brighter. A swap above 0.5
    /// samples the grain turned ninety degrees.
    pub dress: [Vec4; PALETTE_SIZE as usize],
    /// Every wall colour in the city, by `buildings::paint_slot`.
    ///
    /// A table rather than a `base_color` a material, because a wall is one
    /// draw with every other wall of its mesh *and its material*: with a
    /// material a colour, Landshüpf's twelve plasters over its three classes
    /// took a street from 19 ms a frame to 21; with this it is under 19 again. The house carries its slot in a `MeshTag`
    /// instead, and the shader looks both tables up with it.
    pub paint: [Vec4; PAINT_SLOTS],
    /// Bays across a building face, and storeys up it.
    pub grid: Vec2,
}

impl Default for FacadeSettings {
    fn default() -> Self {
        Self {
            // Overwritten by `for_class`. A grid of ones would make the whole
            // face one cell, which is wrong rather than merely plain, so the
            // default is the commonest class instead of a placeholder.
            pane: rect(FacadeClass::Lowrise.pane(1)),
            ground: rect(FacadeClass::Lowrise.pane(0)),
            grid: Vec2::from(FacadeClass::Lowrise.grid()),
            dress: [Vec4::new(GRAIN_TILE, 0.70, GRAIN_RELIEF, 0.0); PALETTE_SIZE as usize],
            paint: [Vec4::ONE; PAINT_SLOTS],
        }
    }
}

/// One pane rectangle as the shader wants it.
fn rect(pane: Pane) -> Vec4 {
    Vec4::new(pane.u0, pane.u1, pane.v0, pane.v1)
}

/// The grain half of a facade material.
///
/// Five maps, and the last three are recent. The colour and the normal were
/// here from the start; the roughness and the occlusion were downloaded with
/// them, sat on disk unopened, and were the reason a wall in this city had one
/// gloss from the mortar joint to the middle of the brick. See `dress` in the
/// shader for what each one is allowed to do.
///
/// Every one is an `Option` because the scanned sets are an optional download
/// (see [`super::material`]) — but a *missing* texture binds Bevy's white
/// fallback, and white is not a no-op for a normal map. `for_district` zeroes
/// the strength and the relief when there is no set rather than relying on the
/// texture to be neutral.
///
/// # One sampler for all five
///
/// Only `color` declares a sampler; the shader reads every other map through
/// it. That is not tidiness, it is a hard limit: Metal allows sixteen samplers
/// in a fragment stage, `StandardMaterial` alone declares most of them, and a
/// sampler each for the three new maps took the facade pipeline to seventeen
/// and stopped it being created at all. Sharing costs nothing here — all five
/// maps are tiled, filtered and anisotropic in exactly the same way, and three
/// of them come out of the same photogrammetry set as the first.
#[derive(Asset, AsBindGroup, Reflect, Clone, Default)]
pub struct FacadeGrain {
    #[uniform(100)]
    pub settings: FacadeSettings,
    #[texture(101)]
    #[sampler(102)]
    pub color: Option<Handle<Image>>,
    #[texture(103)]
    pub normal: Option<Handle<Image>>,
    #[texture(105)]
    pub roughness: Option<Handle<Image>>,
    #[texture(107)]
    pub occlusion: Option<Handle<Image>>,
    /// The shared micro-detail map, painted rather than scanned, so this one is
    /// there whether or not anything was downloaded. See
    /// [`super::texture::detail`].
    #[texture(109)]
    pub detail: Option<Handle<Image>>,
}

impl MaterialExtension for FacadeGrain {
    fn fragment_shader() -> ShaderRef {
        SHADER.into()
    }

    /// The same file. It branches on `PREPASS_PIPELINE` and writes a g-buffer
    /// instead of a lit colour — the shape Bevy's own `pbr.wesl` uses, and the
    /// reason the grain is computed in one place rather than in two shaders
    /// that would have to be kept in step by hand.
    ///
    /// Without this the extension would fall through to `StandardMaterial`'s
    /// deferred shader, and every wall in the city would go into the g-buffer
    /// with its painted texture and none of its scanned grain — which is not a
    /// crash, and is exactly the kind of silent loss that is hard to spot in a
    /// screenshot.
    fn deferred_fragment_shader() -> ShaderRef {
        SHADER.into()
    }
}

/// What every building in the city is drawn with.
pub type FacadeMaterial = ExtendedMaterial<StandardMaterial, FacadeGrain>;

pub struct FacadePlugin;

impl Plugin for FacadePlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(MaterialPlugin::<FacadeMaterial>::default());
    }
}

/// Which scanned set each of a district's four palette slots is built from.
///
/// A district is not made of one material — a residential street is brick and
/// render and the odd painted terrace, and an industrial one is concrete with
/// brick warehouses in it. Four slots is what the palette already gives, so
/// four walls per district costs nothing: the materials exist either way.
pub fn walls_for(district: super::citygen::District) -> [&'static str; 4] {
    use super::citygen::District::*;
    match district {
        Residential => [set::BRICK, set::BRICK_PALE, set::BRICK_OLD, set::PLASTER],
        Midtown => [
            set::BRICK_PALE,
            set::PLASTER,
            set::CONCRETE_ROUGH,
            set::BRICK,
        ],
        Downtown => [
            set::CONCRETE,
            set::CONCRETE_ROUGH,
            set::PLASTER,
            set::CONCRETE,
        ],
        Industrial => [
            set::CONCRETE_ROUGH,
            set::BRICK_OLD,
            set::CONCRETE,
            set::BRICK_PALE,
        ],
        // Parks have almost nothing standing on them; whatever does is a
        // pavilion or a substation.
        Park => [
            set::CONCRETE,
            set::CONCRETE_ROUGH,
            set::BRICK_OLD,
            set::CONCRETE,
        ],
    }
}

/// The wall one palette slot of a district is built from.
pub fn grain_for(district: super::citygen::District, slot: usize) -> &'static str {
    let walls = walls_for(district);
    walls[slot % walls.len()]
}

/// And in a rendered town, which render each palette slot is.
///
/// This was one scan for all six, and it was the one with the render falling
/// off in patches: every house in the Altstadt had the same three bald spots in
/// a different paint. Landshut looks after its postcard. So most walls are
/// sound, and one in six is still waiting for the scaffolding.
///
/// With how much of each scan's relief to believe. The two sound ones carry
/// theirs almost entirely at the size of a single texel, where a sun that only
/// grazes the wall lights every other pixel of it and the render comes out as
/// salt and pepper; what is broad enough to be seen survives being halved.
const RENDER: [(&str, f32); 6] = [
    (set::PLASTER_SMOOTH, 0.42),
    (set::PLASTER_RUBBED, 0.55),
    (set::PLASTER_SMOOTH, 0.42),
    (set::PLASTER, 1.0),
    (set::PLASTER_RUBBED, 0.55),
    (set::PLASTER_SMOOTH, 0.42),
];

/// How the grain is dressed for each of a district's palette slots.
///
/// The scans differ per slot too, but dressing them differently on top is what
/// stops the same brick reappearing across districts. Scale is the strongest
/// lever — the same brick at 1.7m and at 3.0m reads as two different bricks,
/// because what the eye measures is the course height against the storey — and
/// a quarter turn breaks the last of the resemblance. Both are free: numbers in
/// a uniform that already exists, so the city's material count does not move.
///
/// The strengths were raised across the board when the roughness and the
/// occlusion maps were finally bound. They had been held down because the
/// colour map was the *only* thing the scan was allowed to say, so every bit of
/// contrast it asked for had to be paid out of the district's own colour — and
/// past about 0.7 a brick wall stopped being the colour the palette said it
/// was. With the gloss variation and the baked occlusion carrying the relief
/// instead, the same visible detail costs far less of the albedo, and the
/// numbers can go where the photograph actually is.
const DRESS: [(f32, f32, bool); 6] = [
    (1.75, 0.86, false),
    (2.40, 0.74, true),
    (2.05, 0.92, true),
    (3.00, 0.78, false),
    // The two the sixth palette slot brought with it. They matter most in a
    // rendered town, where every slot draws the same plaster and the dressing
    // is the only thing left telling one wall from the next.
    (2.20, 0.68, false),
    (1.55, 0.88, true),
];

impl FacadeGrain {
    /// The grain for one district, or a bare extension if it was never
    /// downloaded — in which case the shader multiplies by a white texture and
    /// the painted facade shows through untouched.
    /// `detail` is the shared micro-detail map, which is painted rather than
    /// downloaded and is therefore never absent — it is the one part of a
    /// facade's material that a fresh clone gets in full.
    pub fn for_district(
        library: &MaterialLibrary,
        style: crate::core::config::CityStyle,
        district: super::citygen::District,
        palette: usize,
        detail: Handle<Image>,
    ) -> Self {
        // A rendered town is all render; every other town has a wall per
        // district and per slot. See `CityStyle::rendered`. A clone fetched
        // before there were three of them still has the first.
        let (scanned, trust) = if style.rendered() {
            let (render, trust) = RENDER[palette % RENDER.len()];
            match library.get(render) {
                Some(scanned) => (Some(scanned), trust),
                None => (library.get(set::PLASTER), 1.0),
            }
        } else {
            (library.get(grain_for(district, palette)), 1.0)
        };
        Self {
            settings: FacadeSettings {
                // All six, though only the slots that drew this set are ever
                // looked up here: what makes two materials one is that nothing
                // in them depends on the slot any more.
                dress: DRESS.map(|(tile, strength, swap)| {
                    // Nothing scanned means nothing to say. An absent texture
                    // binds Bevy's white fallback, and while white is harmless
                    // as a colour modulation — it normalises against its own
                    // mean, which is also white — a white *normal* map decodes
                    // to (1, 1, 1), which is a constant forty-five degree tilt
                    // applied to every wall in the city. It never crashed and
                    // never looked broken enough to chase; it just lit the
                    // fallback city from a direction that does not exist.
                    let (strength, relief) = match scanned {
                        Some(_) => (strength, GRAIN_RELIEF * trust),
                        None => (0.0, 0.0),
                    };
                    Vec4::new(tile, strength, relief, if swap { 1.0 } else { 0.0 })
                }),
                ..default()
            },
            color: scanned.map(|s| s.color.clone()),
            normal: scanned.map(|s| s.normal.clone()),
            roughness: scanned.map(|s| s.roughness.clone()),
            // Some of the sets ship without an occlusion map. White is
            // the right fallback for this one — it is a multiplier — so the
            // `Option` inside the `Option` can flatten.
            occlusion: scanned.and_then(|s| s.occlusion.clone()),
            detail: Some(detail),
        }
    }

    /// Tells the shader which window grid this material's facade was painted
    /// with.
    ///
    /// The grid belongs to the height class and the grain belongs to the
    /// district, and the material is the product of the two — so this is a
    /// second step rather than another argument to `for_district`, which would
    /// otherwise rebuild the same grain once per class.
    ///
    /// It has to be the same grid `texture::facade` painted and the same one
    /// `world::shell` cut the reveals from. All three read
    /// [`FacadeClass::pane`]; none of them has its own copy of the numbers.
    pub fn for_class(mut self, class: FacadeClass) -> Self {
        self.settings.grid = Vec2::from(class.grid());
        self.settings.pane = rect(class.pane(1));
        self.settings.ground = rect(class.pane(0));
        self
    }
}

/// Loaded so the shader is compiled before the first building is drawn rather
/// than on the frame one comes into view.
#[derive(Resource)]
pub struct FacadeShader(#[allow(dead_code)] Handle<Shader>);

pub fn load_shader(mut commands: Commands, asset_server: Res<AssetServer>) {
    commands.insert_resource(FacadeShader(asset_server.load(SHADER)));
}

#[cfg(test)]
mod tests {
    use super::super::citygen::District;
    use super::*;

    /// The window grid reaches the shader through a uniform, the texture
    /// through a painting function, and the geometry through `world::shell`.
    /// All three read [`FacadeClass::pane`]; this is the one that checks the
    /// copy in the uniform still says what the other two were built from. Get
    /// it wrong and every room in the city sits a bay to one side of its own
    /// window.
    #[test]
    fn the_shader_is_told_the_grid_the_facade_was_painted_with() {
        for class in FacadeClass::ALL {
            let settings = FacadeGrain::default().for_class(class).settings;
            assert_eq!(
                settings.grid,
                Vec2::from(class.grid()),
                "{class:?} is drawn on a different grid than it is painted on"
            );
            assert_eq!(settings.pane, rect(class.pane(1)), "{class:?}, upstairs");
            assert_eq!(
                settings.ground,
                rect(class.pane(0)),
                "{class:?}, ground floor"
            );
        }
    }

    /// A pane rectangle that runs backwards, or off its own cell, would put the
    /// room behind the wall instead of behind the glass — and because the
    /// shader divides by the rectangle's width, a zero-width one takes a whole
    /// facade with it.
    #[test]
    fn every_pane_is_a_rectangle_with_wall_left_around_it() {
        for class in FacadeClass::ALL {
            for row in [0, 1] {
                let pane = rect(class.pane(row));
                let (u0, u1, v0, v1) = (pane.x, pane.y, pane.z, pane.w);
                assert!(
                    0.0 < u0 && u0 < u1 && u1 < 1.0,
                    "{class:?} row {row} spans {u0}..{u1} across its cell"
                );
                assert!(
                    0.0 < v0 && v0 < v1 && v1 < 1.0,
                    "{class:?} row {row} spans {v0}..{v1} up its cell"
                );
            }
        }
    }

    /// The ground storey is the one a pedestrian looks into, and it is a
    /// shopfront rather than a window everywhere but on a house. The shader
    /// carries two rectangles precisely so that it can be — if they came out
    /// equal, the second uniform would be dead weight.
    #[test]
    fn a_shopfront_is_not_the_window_above_it() {
        for class in FacadeClass::ALL {
            let ground = rect(class.pane(0));
            let upstairs = rect(class.pane(1));
            assert_eq!(
                ground != upstairs,
                class.has_shopfronts(),
                "{class:?} has shopfronts: {}, but its ground floor {} the \
                 storeys above",
                class.has_shopfronts(),
                if ground == upstairs {
                    "matches"
                } else {
                    "differs from"
                }
            );
            if class.has_shopfronts() {
                // Not that it is bigger — a curtain-walled tower glazes edge
                // to edge and its windows are wider than any shopfront. What
                // makes a shopfront one is that it comes down to the pavement.
                assert!(
                    ground.z < upstairs.z,
                    "{class:?}'s shopfront starts higher up its cell ({}) than \
                     the windows above it ({})",
                    ground.z,
                    upstairs.z
                );
            }
        }
    }

    const DISTRICTS: [District; 5] = [
        District::Downtown,
        District::Midtown,
        District::Residential,
        District::Industrial,
        District::Park,
    ];

    #[test]
    fn brick_goes_where_people_live_and_concrete_where_they_work() {
        let homes = walls_for(District::Residential);
        assert!(
            homes.iter().filter(|w| w.starts_with("Bricks")).count() >= 3,
            "a residential street should be mostly brick, got {homes:?}"
        );
        let towers = walls_for(District::Downtown);
        assert!(
            towers.iter().filter(|w| w.starts_with("Concrete")).count() >= 3,
            "downtown should be mostly concrete, got {towers:?}"
        );
    }

    #[test]
    fn no_district_is_built_from_a_single_wall() {
        // The whole reason for the extra sets: one material repeated four ways
        // is exactly what this replaced.
        for district in DISTRICTS {
            let walls = walls_for(district);
            let distinct: std::collections::HashSet<_> = walls.iter().collect();
            assert!(
                distinct.len() >= 2,
                "{district:?} is built from one wall: {walls:?}"
            );
        }
    }

    #[test]
    fn the_slot_lookup_stays_inside_its_district() {
        for district in DISTRICTS {
            let walls = walls_for(district);
            for slot in 0..8 {
                assert!(
                    walls.contains(&grain_for(district, slot)),
                    "slot {slot} of {district:?} escaped its own district"
                );
            }
        }
    }

    #[test]
    fn no_two_palette_slots_are_dressed_the_same() {
        // The whole point of the dressing table is that a district's four
        // slots do not look like four copies of one photograph. Two slots
        // agreeing on both scale and orientation would be exactly that.
        for (i, a) in DRESS.iter().enumerate() {
            for b in &DRESS[i + 1..] {
                assert!(
                    (a.0 - b.0).abs() > 0.15 || a.2 != b.2,
                    "two slots share a dressing: {a:?} and {b:?}"
                );
            }
        }
    }

    #[test]
    fn every_dressing_is_a_usable_one() {
        for (tile, strength, _) in DRESS {
            assert!(
                (1.0..=4.0).contains(&tile),
                "a wall grain tiled at {tile}m is either mush or wallpaper"
            );
            assert!((0.0..=1.0).contains(&strength));
        }
    }

    #[test]
    fn every_district_names_sets_the_fetch_script_knows() {
        for district in DISTRICTS {
            for wall in walls_for(district) {
                assert!(
                    set::ALL.contains(&wall),
                    "{district:?} asks for {wall}, which nothing downloads"
                );
            }
        }
    }

    #[test]
    fn the_grain_is_tiled_at_roughly_the_size_it_was_photographed() {
        for row in FacadeSettings::default()
            .dress
            .into_iter()
            .chain(DRESS.map(|(tile, strength, _)| Vec4::new(tile, strength, GRAIN_RELIEF, 0.0)))
        {
            let [tile, strength, relief, _] = row.to_array();
            assert!(
                (1.0..=4.0).contains(&tile),
                "a wall grain tiled at {}m is either mush or wallpaper",
                tile
            );
            // The shader mixes towards the scan's own contrast, so anything above
            // 1 over-swings: the wall would go darker than the darkest thing in the
            // photograph and brighter than the brightest.
            assert!(
                (0.0..=1.0).contains(&strength),
                "grain strength {} is outside what the mix can mean",
                strength
            );
            assert!(
                (0.0..=2.0).contains(&relief),
                "relief {} would tilt the surface past the wall it sits on",
                relief
            );
        }
    }
}
