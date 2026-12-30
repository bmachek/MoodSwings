//! Turning city layout data into meshes, materials and colliders.
//!
//! Every building, kerb and roof shares ONE unit-cube mesh handle and is sized
//! by its transform; every block top shares one unit quad. Bevy batches
//! entities that share a mesh *and* material handle into a single draw call, so
//! the city costs roughly one draw call per material rather than one per
//! building.
//!
//! Texturing widens that material table, and it is worth being honest about the
//! trade. A facade needs its window grid to match the building's height, and
//! that is a property of the entity, not the material — so buildings are
//! bucketed into four height classes and the table becomes
//! `districts x palette x class`, about eighty materials instead of twenty.
//! Eighty draw calls for an entire city is still nothing; eighty *thousand*
//! would not be, which is why the bucket count stays small and fixed.
//!
//! The cube mesh is built here rather than taken from `Cuboid`, whose UVs are
//! rotated a quarter turn on the ±X faces and flipped on -Z. That is invisible
//! on noise and glaring on a window grid: two walls of every building would
//! have had their floors running vertically.
//!
//! The collider is a unit cube too: Avian scales colliders by the entity's
//! global transform, so the same scale drives visual and physical size and the
//! two can never drift apart.

use avian3d::prelude::*;
use bevy::math::Affine2;
use bevy::mesh::MeshTag;
use bevy::platform::collections::HashMap;
use bevy::prelude::*;
use bevy::render::mesh::{Indices, PrimitiveTopology};

use super::citygen::{Block, Building, District, PALETTE_SIZE, Quarter};
use crate::core::config::CityStyle;
use bevy::camera::visibility::VisibilityRange;
use bevy::light::NotShadowCaster;

use super::rooftop::{self, RoofKit};
use super::shell::{self, ShellKit};
use super::texture::{self, FacadeClass};

/// Pavement height above the road surface.
pub const SIDEWALK_HEIGHT: f32 = 0.28;

/// Height of the plinth course at the foot of every building, in metres.
///
/// Buildings met the pavement at a bare edge, which is the join a real street
/// never has: there is always a plinth, a step, a stall riser or at minimum a
/// change of material, and its shadow line is what makes a wall look like it is
/// *standing on* the ground rather than pushed into it.
const PLINTH_HEIGHT: f32 = 0.62;
/// How far the plinth stands proud of the wall above it.
const PLINTH_PROUD: f32 = 0.11;
/// The palette slot a building up on the hill wears: the cream one, in the
/// Landshüpf palette (`style_palette`), which is the only style with a hill
/// to stand anything on. Whitewash is what a Bavarian castle is rendered in,
/// and the one colour a roll across six pastels could not be trusted to land
/// on.
const CASTLE_PALETTE: u8 = 2;

/// How narrow a part of a mapped building has to be before it is a jog in a
/// wall rather than a wing of the building — see `Building::annex`.
///
/// Two and a half metres. A room is three, a corridor is one and a half, and
/// the bake's own floor is `MIN_SIDE = 1.5`. Below this nothing was ever
/// *built* as a separate mass: it is the step in the frontage where the
/// terrace was widened in 1740, and the thing that gave it away was its own
/// gabled roof cap standing out of the side of the roof next to it, at the
/// same ridge height, two metres wide.
const SLIVER: f32 = 2.5;

/// How far away the plinth stops being drawn, before `lod_scale`.
///
/// It is eleven centimetres deep. Past a couple of hundred metres that is well
/// under a pixel, and all it contributes is another edge for the anti-aliasing
/// to chew on.
const PLINTH_RANGE: f32 = 400.0;

/// Roughly how wide a paving slab or a patch of grass should be, in metres.
const GROUND_TILE: f32 = 2.6;

/// And roughly how wide one repeat of a flat roof's chippings should be.
///
/// A metre and a half. The roof used to carry a *fixed repeat count* — six,
/// over whatever size of unit cube it was scaled onto — so a ten-metre house
/// got a repeat every one and a half metres and a forty-metre block got one
/// every seven. At seven metres a gravel photograph is not gravel, it is a
/// smear with streaks in it, and from any rooftop or any aerial that is the
/// largest surface in the frame. The same bucket machinery the paving already
/// uses fixes it: pick the tiling that lands nearest the true size.
const ROOF_GRAIN: f32 = 1.6;

/// Tilings a flat roof may be drawn at. Wider than [`GROUND_BUCKETS`] at both
/// ends, because a roof runs from a four-metre outhouse to a forty-metre slab
/// and a paved apron never does.
const ROOF_BUCKETS: [f32; 5] = [3.0, 6.0, 10.0, 16.0, 26.0];
/// Tiling factors block tops are quantised to, so they can share materials.
const GROUND_BUCKETS: [f32; 4] = [8.0, 12.0, 17.0, 24.0];

const CLASS_COUNT: usize = FacadeClass::ALL.len();

#[derive(Resource)]
pub struct CityAssets {
    pub unit_cube: Handle<Mesh>,
    /// The same cube with its vertical arrises taken off — see
    /// [`chamfered_cube_mesh`]. For anything a player sees the corner of: the
    /// plinth at their feet, the capping slab against the sky, the far box a
    /// whole district is drawn as, and the church.
    pub stone_cube: Handle<Mesh>,
    /// A 1x1 quad in the XZ plane, laid over each block as its walking surface.
    unit_quad: Handle<Mesh>,
    /// Indexed by `paint_slot * CLASS_COUNT + class`. Many entries are the same
    /// material: the colour is not in it, see `FacadeSettings::paint`.
    building: Vec<Handle<super::facade::FacadeMaterial>>,
    /// Each material in `building` once.
    facade_materials: Vec<Handle<super::facade::FacadeMaterial>>,
    /// The same colours as `building`, as plain paint with no windows on it.
    /// Indexed by `district_index * PALETTE_SIZE + palette`.
    plain: Vec<Handle<StandardMaterial>>,
    /// One per entry in [`ROOF_BUCKETS`].
    roof: Vec<Handle<StandardMaterial>>,
    /// The kerb face, tiled for a band a quarter of a metre tall.
    kerb: Handle<StandardMaterial>,
    park_kerb: Handle<StandardMaterial>,
    /// The same concrete, tiled for something with two comparable dimensions —
    /// a church wall, a parking deck, a stand. Separate from `kerb` only
    /// because a unit cube's faces carry UVs from zero to one whatever they are
    /// scaled to, so the tiling that suits a thirty-metre strip a quarter of a
    /// metre tall does not suit anything else in the city.
    concrete: Handle<StandardMaterial>,
    brick: Handle<StandardMaterial>,
    /// One per entry in [`GROUND_BUCKETS`].
    paving: Vec<Handle<StandardMaterial>>,
    /// One per entry in [`GROUND_BUCKETS`], and not a `StandardMaterial`: open
    /// ground is the one surface in the city big enough to need variation above
    /// the size of its own texture. See `world::ground`.
    grass: Vec<Handle<super::ground::GroundMaterial>>,
    /// An eight-sided unit cone — the church spire, built once here because
    /// chunks respawn and a mesh added per spawn would leak.
    spire: Handle<Mesh>,
}

/// Marks which chunk an entity belongs to, so streaming can despawn it.
#[derive(Component, Clone, Copy, PartialEq, Eq)]
pub struct ChunkOf(pub IVec2);

fn district_index(district: District) -> usize {
    match district {
        District::Downtown => 0,
        District::Midtown => 1,
        District::Residential => 2,
        District::Industrial => 3,
        District::Park => 4,
    }
}

/// Four tones per district, tinting a shared greyscale facade. Blocks of
/// colour are still the art direction; the texture only says where the windows
/// are.
fn palette(district: District) -> [Color; PALETTE_SIZE as usize] {
    match district {
        District::Downtown => [
            Color::srgb(0.42, 0.48, 0.58),
            Color::srgb(0.33, 0.40, 0.51),
            Color::srgb(0.53, 0.58, 0.63),
            Color::srgb(0.28, 0.35, 0.45),
            Color::srgb(0.38, 0.44, 0.50),
            Color::srgb(0.46, 0.50, 0.56),
        ],
        District::Midtown => [
            Color::srgb(0.61, 0.58, 0.53),
            Color::srgb(0.50, 0.48, 0.46),
            Color::srgb(0.69, 0.65, 0.58),
            Color::srgb(0.44, 0.43, 0.43),
            Color::srgb(0.57, 0.54, 0.52),
            Color::srgb(0.64, 0.61, 0.55),
        ],
        District::Residential => [
            Color::srgb(0.71, 0.58, 0.48),
            Color::srgb(0.77, 0.69, 0.56),
            Color::srgb(0.60, 0.47, 0.39),
            Color::srgb(0.66, 0.61, 0.52),
            Color::srgb(0.74, 0.66, 0.60),
            Color::srgb(0.68, 0.63, 0.45),
        ],
        District::Industrial => [
            Color::srgb(0.48, 0.46, 0.42),
            Color::srgb(0.56, 0.45, 0.36),
            Color::srgb(0.39, 0.40, 0.41),
            Color::srgb(0.51, 0.49, 0.44),
            Color::srgb(0.45, 0.43, 0.39),
            Color::srgb(0.53, 0.50, 0.47),
        ],
        District::Park => [Color::srgb(0.30, 0.44, 0.26); PALETTE_SIZE as usize],
    }
}

/// A style's own palette for a district, where the postcard demands one —
/// `None` falls back to the generic city's. Only the districts a style is
/// *about* are overridden: Landshüpf is its pastel Altstadt, New Dork its
/// steel and brownstone, and nobody has opinions about industrial estates.
fn style_palette(style: CityStyle, district: District) -> Option<[Color; PALETTE_SIZE as usize]> {
    match (style, district) {
        // The Altstadt, off the houses that actually stand on it. Landshut's
        // one famous street is a hundred lime-rendered Bürgerhäuser and the
        // point of it is that *no two neighbours match* — ochre beside sage
        // beside dusty rose beside cream — so a four-tone palette was never
        // going to get there whatever the four tones were. This is what the
        // sixth and fifth slots were added for.
        //
        // Lime render, not paint: every one of these is a pigment stirred into
        // whitewash, which is why they are all pale, all slightly chalky, and
        // none of them saturated. A strong colour here reads as a seaside town
        // and not a Bavarian one.
        //
        // Landshut has no downtown — the old town *is* the middle — so all
        // three districts wear the same six.
        (CityStyle::Landshuepf, District::Residential | District::Midtown | District::Downtown) => {
            Some([
                // Ochre, which is the one everybody remembers.
                Color::srgb(0.87, 0.73, 0.45),
                // Terracotta thinned into the lime until it is nearly salmon.
                Color::srgb(0.85, 0.62, 0.51),
                // Cream, the colour of the render with nothing in it.
                Color::srgb(0.93, 0.89, 0.78),
                // Sage: green earth, and there is more of it there than anybody
                // expects.
                Color::srgb(0.73, 0.78, 0.63),
                // Dusty rose.
                Color::srgb(0.84, 0.69, 0.70),
                // And the pale blue-grey that turns up once a block.
                Color::srgb(0.71, 0.77, 0.81),
            ])
        }
        (CityStyle::NewDork, District::Downtown) => Some([
            Color::srgb(0.34, 0.38, 0.44),
            Color::srgb(0.28, 0.28, 0.32),
            Color::srgb(0.46, 0.36, 0.30),
            Color::srgb(0.24, 0.30, 0.40),
            Color::srgb(0.40, 0.42, 0.46),
            Color::srgb(0.30, 0.34, 0.38),
        ]),
        (CityStyle::NewDork, District::Residential | District::Midtown) => Some([
            Color::srgb(0.52, 0.34, 0.26),
            Color::srgb(0.44, 0.30, 0.26),
            Color::srgb(0.60, 0.44, 0.34),
            Color::srgb(0.38, 0.32, 0.30),
            Color::srgb(0.48, 0.38, 0.32),
            Color::srgb(0.56, 0.38, 0.28),
        ]),
        (CityStyle::Londoof, District::Residential | District::Midtown) => Some([
            Color::srgb(0.56, 0.34, 0.27),
            Color::srgb(0.63, 0.55, 0.48),
            Color::srgb(0.74, 0.70, 0.62),
            Color::srgb(0.42, 0.30, 0.26),
            Color::srgb(0.60, 0.38, 0.30),
            Color::srgb(0.68, 0.62, 0.56),
        ]),
        (CityStyle::Minga, District::Residential | District::Midtown) => Some([
            Color::srgb(0.88, 0.80, 0.60),
            Color::srgb(0.83, 0.71, 0.48),
            Color::srgb(0.91, 0.87, 0.74),
            Color::srgb(0.77, 0.66, 0.47),
            Color::srgb(0.85, 0.75, 0.55),
            Color::srgb(0.80, 0.78, 0.66),
        ]),
        (CityStyle::Paree, District::Downtown | District::Midtown | District::Residential) => {
            Some([
                Color::srgb(0.86, 0.82, 0.72),
                Color::srgb(0.82, 0.78, 0.68),
                Color::srgb(0.89, 0.85, 0.76),
                Color::srgb(0.55, 0.57, 0.60),
                Color::srgb(0.84, 0.80, 0.71),
                Color::srgb(0.78, 0.75, 0.68),
            ])
        }
        _ => None,
    }
}

/// The quarters' own palettes, overriding the district's where a block sits
/// in one. This is most of what makes a quarter legible from the street:
/// the same city, suddenly wearing somebody else's colours.
fn quarter_palette(quarter: Quarter) -> [Color; PALETTE_SIZE as usize] {
    match quarter {
        Quarter::Italia => [
            Color::srgb(0.72, 0.44, 0.30),
            Color::srgb(0.80, 0.62, 0.38),
            Color::srgb(0.84, 0.74, 0.58),
            Color::srgb(0.62, 0.33, 0.26),
            Color::srgb(0.78, 0.56, 0.32),
            Color::srgb(0.70, 0.52, 0.40),
        ],
        Quarter::Fernost => [
            Color::srgb(0.60, 0.20, 0.16),
            Color::srgb(0.78, 0.62, 0.28),
            Color::srgb(0.36, 0.52, 0.42),
            Color::srgb(0.48, 0.46, 0.44),
            Color::srgb(0.70, 0.28, 0.22),
            Color::srgb(0.28, 0.34, 0.40),
        ],
    }
}

/// The six plasters past the style's own, in the order of
/// [`Plaster`](super::citygen::Plaster) from `White` on. Worn only by houses
/// known to wear them, whatever district they stand in.
///
/// Still lime, however strong: each is the photograph's colour pulled a little
/// towards the wall it was mixed for, because an afternoon in June has already
/// been added to the photograph and the game adds its own.
const PLASTERS: [Color; PALETTE_SIZE as usize] = [
    Color::srgb(0.93, 0.93, 0.90),
    Color::srgb(0.69, 0.70, 0.71),
    Color::srgb(0.77, 0.40, 0.30),
    Color::srgb(0.68, 0.60, 0.50),
    Color::srgb(0.50, 0.61, 0.45),
    Color::srgb(0.88, 0.69, 0.31),
];
/// Their group in the material tables, after the districts' and the quarters'.
const PLASTER_GROUP: usize = 7;

/// Which slot of the material tables paints this wall: `group * PALETTE_SIZE +
/// palette`, with a palette past the style's six in a group of its own.
fn paint_slot(district: District, quarter: Option<Quarter>, palette: u8) -> usize {
    let (group, palette) = match (palette.checked_sub(PALETTE_SIZE), quarter) {
        (Some(plaster), _) => (PLASTER_GROUP, plaster),
        (None, Some(quarter)) => (quarter_index(quarter), palette),
        (None, None) => (district_index(district), palette),
    };
    group * PALETTE_SIZE as usize + palette as usize
}

/// Which district's wall grain a quarter borrows. There are six scanned wall
/// sets in the whole game; a quarter recolours, it does not re-photograph.
fn quarter_grain(quarter: Quarter) -> District {
    match quarter {
        Quarter::Italia => District::Residential,
        Quarter::Fernost => District::Midtown,
    }
}

/// Material-table group index: the five districts first, then the quarters.
fn quarter_index(quarter: Quarter) -> usize {
    5 + match quarter {
        Quarter::Italia => 0,
        Quarter::Fernost => 1,
    }
}

/// A unit cube whose six faces all agree about which way is up.
///
/// Side faces run U along their horizontal axis and V from the bottom edge to
/// the top; the top and bottom map U to X and V to Z. Without that, a facade
/// texture arrives sideways on two walls out of four.
fn unit_cube_mesh() -> Mesh {
    // (position, normal, uv), four vertices per face.
    let faces: [([f32; 3], [f32; 3], [f32; 2]); 24] = [
        // +Z
        ([-0.5, -0.5, 0.5], [0.0, 0.0, 1.0], [0.0, 0.0]),
        ([0.5, -0.5, 0.5], [0.0, 0.0, 1.0], [1.0, 0.0]),
        ([0.5, 0.5, 0.5], [0.0, 0.0, 1.0], [1.0, 1.0]),
        ([-0.5, 0.5, 0.5], [0.0, 0.0, 1.0], [0.0, 1.0]),
        // -Z
        ([0.5, -0.5, -0.5], [0.0, 0.0, -1.0], [0.0, 0.0]),
        ([-0.5, -0.5, -0.5], [0.0, 0.0, -1.0], [1.0, 0.0]),
        ([-0.5, 0.5, -0.5], [0.0, 0.0, -1.0], [1.0, 1.0]),
        ([0.5, 0.5, -0.5], [0.0, 0.0, -1.0], [0.0, 1.0]),
        // +X
        ([0.5, -0.5, 0.5], [1.0, 0.0, 0.0], [0.0, 0.0]),
        ([0.5, -0.5, -0.5], [1.0, 0.0, 0.0], [1.0, 0.0]),
        ([0.5, 0.5, -0.5], [1.0, 0.0, 0.0], [1.0, 1.0]),
        ([0.5, 0.5, 0.5], [1.0, 0.0, 0.0], [0.0, 1.0]),
        // -X
        ([-0.5, -0.5, -0.5], [-1.0, 0.0, 0.0], [0.0, 0.0]),
        ([-0.5, -0.5, 0.5], [-1.0, 0.0, 0.0], [1.0, 0.0]),
        ([-0.5, 0.5, 0.5], [-1.0, 0.0, 0.0], [1.0, 1.0]),
        ([-0.5, 0.5, -0.5], [-1.0, 0.0, 0.0], [0.0, 1.0]),
        // +Y
        ([-0.5, 0.5, 0.5], [0.0, 1.0, 0.0], [0.0, 0.0]),
        ([0.5, 0.5, 0.5], [0.0, 1.0, 0.0], [1.0, 0.0]),
        ([0.5, 0.5, -0.5], [0.0, 1.0, 0.0], [1.0, 1.0]),
        ([-0.5, 0.5, -0.5], [0.0, 1.0, 0.0], [0.0, 1.0]),
        // -Y
        ([-0.5, -0.5, -0.5], [0.0, -1.0, 0.0], [0.0, 0.0]),
        ([0.5, -0.5, -0.5], [0.0, -1.0, 0.0], [1.0, 0.0]),
        ([0.5, -0.5, 0.5], [0.0, -1.0, 0.0], [1.0, 1.0]),
        ([-0.5, -0.5, 0.5], [0.0, -1.0, 0.0], [0.0, 1.0]),
    ];

    let indices: Vec<u32> = (0..6u32)
        .flat_map(|face| {
            let base = face * 4;
            [base, base + 1, base + 2, base + 2, base + 3, base]
        })
        .collect();

    Mesh::new(
        PrimitiveTopology::TriangleList,
        bevy::asset::RenderAssetUsages::default(),
    )
    .with_inserted_attribute(
        Mesh::ATTRIBUTE_POSITION,
        faces.iter().map(|(p, _, _)| *p).collect::<Vec<_>>(),
    )
    .with_inserted_attribute(
        Mesh::ATTRIBUTE_NORMAL,
        faces.iter().map(|(_, n, _)| *n).collect::<Vec<_>>(),
    )
    .with_inserted_attribute(
        Mesh::ATTRIBUTE_UV_0,
        faces.iter().map(|(_, _, uv)| *uv).collect::<Vec<_>>(),
    )
    .with_inserted_indices(Indices::U32(indices))
}

/// How many faces a spire's helm has — see the note where it is built.
pub const SPIRE_SIDES: u32 = 8;

/// How much is taken off a stone corner, as a fraction of the box it is on.
///
/// A fraction rather than a length because these cubes are shared and scaled
/// by their transforms, and it works here for one reason: every use of the
/// chamfered cube is scaled by a *footprint* on both horizontal axes, so a
/// building twelve metres across gets a hundred-millimetre chamfer and a
/// five-metre one gets forty. Both are the right order for weathered masonry.
/// The vertical axis is not chamfered at all, which is what makes that safe —
/// a capping slab is a hundred and twenty millimetres thick and a fraction of
/// *that* would be nothing.
pub const CHAMFER: f32 = 0.008;

/// A unit cube with its four vertical arrises taken off.
///
/// Every vertical corner in this city was a mathematically perfect ninety
/// degrees with a one-pixel specular terminator down it. Real masonry corners
/// are quoined, rounded, or at the very least weathered; a razor arris is the
/// single strongest "this is a box" cue there is, it survives every level of
/// detail, and on the plain far box it is the *only* thing left to look at.
///
/// Twenty-eight triangles instead of twelve, on one shared mesh, so it costs
/// no draw call and nothing per building. The horizontal arrises are left
/// square: a chamfer on those would have to be a length rather than a
/// fraction — see [`CHAMFER`] — and the objects that want one (a coping, a
/// cornice) are built at true size by their own modules anyway.
///
/// UVs match [`unit_cube_mesh`] exactly, so a facade painted for one lands the
/// same way on the other: each side face runs U along its own horizontal axis
/// and V from the bottom edge up.
fn chamfered_cube_mesh(chamfer: f32) -> Mesh {
    let c = chamfer.clamp(0.0, 0.25);
    // The eight corners of the plan, anticlockwise from the +Z face.
    let ring = [
        Vec2::new(0.5 - c, 0.5),
        Vec2::new(-0.5 + c, 0.5),
        Vec2::new(-0.5, 0.5 - c),
        Vec2::new(-0.5, -0.5 + c),
        Vec2::new(-0.5 + c, -0.5),
        Vec2::new(0.5 - c, -0.5),
        Vec2::new(0.5, -0.5 + c),
        Vec2::new(0.5, 0.5 - c),
    ];

    let mut positions: Vec<[f32; 3]> = Vec::with_capacity(48);
    let mut normals: Vec<[f32; 3]> = Vec::with_capacity(48);
    let mut uvs: Vec<[f32; 2]> = Vec::with_capacity(48);
    let mut indices: Vec<u32> = Vec::with_capacity(84);

    // The eight uprights: four walls and four chamfers, each with its own
    // vertices so an arris stays an arris rather than being smoothed away.
    for index in 0..8 {
        let (a, b) = (ring[index], ring[(index + 1) % 8]);
        let edge = b - a;
        // Outward, because the ring runs one way round and the plan is convex.
        let out = Vec2::new(edge.y, -edge.x).normalize_or_zero();
        // U runs along the face, the way `unit_cube_mesh` runs it: rightwards
        // seen from outside, which is the outward normal turned a quarter turn.
        let along = Vec2::new(-out.y, out.x);
        let base = positions.len() as u32;
        for (corner, top) in [(a, false), (a, true), (b, true), (b, false)] {
            let y = if top { 0.5 } else { -0.5 };
            positions.push([corner.x, y, corner.y]);
            normals.push([out.x, 0.0, out.y]);
            uvs.push([0.5 + corner.dot(along), if top { 1.0 } else { 0.0 }]);
        }
        indices.extend([base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    // And the two caps, as fans from the middle.
    for top in [true, false] {
        let y = if top { 0.5 } else { -0.5 };
        let up = if top { 1.0 } else { -1.0 };
        let middle = positions.len() as u32;
        positions.push([0.0, y, 0.0]);
        normals.push([0.0, up, 0.0]);
        uvs.push([0.5, 0.5]);
        for corner in ring {
            positions.push([corner.x, y, corner.y]);
            normals.push([0.0, up, 0.0]);
            uvs.push([
                0.5 + corner.x,
                if top { 0.5 - corner.y } else { 0.5 + corner.y },
            ]);
        }
        for index in 0..8u32 {
            let (a, b) = (middle + 1 + index, middle + 1 + (index + 1) % 8);
            if top {
                indices.extend([middle, b, a]);
            } else {
                indices.extend([middle, a, b]);
            }
        }
    }

    Mesh::new(
        PrimitiveTopology::TriangleList,
        bevy::asset::RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, normals)
    .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uvs)
    .with_inserted_indices(Indices::U32(indices))
}

/// Adds a mikktspace tangent basis, or leaves the mesh alone and says so.
///
/// A missing tangent attribute makes the normal-mapped pipeline fail to build
/// rather than fall back, so a loud warning beats a silently black city.
pub fn with_tangents(mut mesh: Mesh) -> Mesh {
    if let Err(error) = mesh.generate_tangents() {
        warn!("no tangents for a mesh, normal maps will be wrong: {error}");
    }
    mesh
}

/// What a flat roof is, as a colour.
///
/// Tar and grey chippings, weathered: about twelve percent in linear light,
/// which is dark. Roofs are the largest surface in any view from above and the
/// one nobody stands on, so getting them wrong is invisible from the street and
/// unmistakable from a rooftop.
const ROOF_TINT: Color = Color::srgb(0.44, 0.43, 0.41);

/// Texture repeats across a kerb face, along it and up it.
///
/// The one deliberately lopsided tiling in the city. A unit cube's side face
/// carries UVs from zero to one however the cube is scaled, and a kerb is scaled
/// to something like thirty metres by a quarter of one — so a square tiling puts
/// three metres of concrete across the length and eight millimetres of it up the
/// height. Stretching the *u* axis instead lands roughly a metre of grain along
/// the kerb and about eighty centimetres up a face that is only twenty-eight
/// high, which is a four-to-one stretch and reads as a brushed kerbstone rather
/// than as the flat grey paint that was there before.
const KERB_TILING: Vec2 = Vec2::new(10.0, 0.4);

/// A concrete surface, scanned if the set was downloaded and painted if not.
///
/// The tint survives either way, which is what `park_kerb` is: the same
/// concrete, browner, because a park's edging is not a city kerbstone.
fn concrete_slab(
    library: &super::material::MaterialLibrary,
    images: &mut Assets<Image>,
    tint: Color,
    tiling: Vec2,
) -> StandardMaterial {
    slab_of(
        library,
        images,
        super::material::set::CONCRETE_ROUGH,
        tint,
        tiling,
    )
}

/// The same, out of whichever scanned set is asked for.
fn slab_of(
    library: &super::material::MaterialLibrary,
    images: &mut Assets<Image>,
    set: &str,
    tint: Color,
    tiling: Vec2,
) -> StandardMaterial {
    let mut slab = StandardMaterial {
        uv_transform: Affine2::from_scale(tiling),
        perceptual_roughness: 0.95,
        ..default()
    };
    match library.get(set) {
        Some(scanned) => {
            scanned.apply(&mut slab);
            slab.base_color = tint;
        }
        None => {
            slab.base_color = tint;
            slab.base_color_texture = Some(images.add(texture::paving()));
            slab.normal_map_texture = Some(images.add(texture::paving_normal()));
        }
    }
    slab
}

/// Nearest tiling factor that puts ground tiles near [`GROUND_TILE`] across a
/// surface `extent` metres wide.
fn roof_bucket(extent: f32) -> usize {
    let wanted = (extent / ROOF_GRAIN).max(1.0);
    ROOF_BUCKETS
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| (*a - wanted).abs().total_cmp(&(*b - wanted).abs()))
        .map(|(i, _)| i)
        .unwrap_or(0)
}

fn ground_bucket(extent: f32) -> usize {
    let wanted = (extent / GROUND_TILE).max(1.0);
    GROUND_BUCKETS
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| (*a - wanted).abs().total_cmp(&(*b - wanted).abs()))
        .map(|(i, _)| i)
        .unwrap_or(0)
}

pub fn build_assets(
    style: CityStyle,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    images: &mut Assets<Image>,
    library: &super::material::MaterialLibrary,
    facades_out: &mut Assets<super::facade::FacadeMaterial>,
    grounds: &mut Assets<super::ground::GroundMaterial>,
    wet: &mut super::weather::WetSurfaces,
) -> CityAssets {
    let districts = [
        District::Downtown,
        District::Midtown,
        District::Residential,
        District::Industrial,
        District::Park,
    ];

    // One micro-detail map for the whole city, painted rather than downloaded.
    // Every other map a wall carries is sized to the wall; this one is sized to
    // the last two metres, where all of them run out at once. See
    // `texture::detail`.
    let detail = images.add(texture::detail());

    // One set of facade maps per height class, shared by every district that
    // has a building of that height.
    let facades: Vec<_> = FacadeClass::ALL
        .iter()
        .map(|&class| {
            let maps = texture::facade(class);
            (
                images.add(maps.base),
                images.add(maps.emissive),
                images.add(maps.surface),
                images.add(maps.normal),
            )
        })
        .collect();

    // The five districts' groups first, then one group per quarter — the
    // same `group * PALETTE_SIZE + palette` addressing throughout, which is
    // what `material_for` and `quarter_index` agree on.
    let groups: Vec<([Color; PALETTE_SIZE as usize], District)> = districts
        .iter()
        .map(|&district| {
            (
                style_palette(style, district).unwrap_or_else(|| palette(district)),
                district,
            )
        })
        .chain(
            [Quarter::Italia, Quarter::Fernost]
                .into_iter()
                .map(|quarter| (quarter_palette(quarter), quarter_grain(quarter))),
        )
        .chain([(PLASTERS, District::Midtown)])
        .collect();

    // One table of every colour, shared by every facade material, so that a
    // material is only a grain and a class.
    let mut paint = [Vec4::ONE; super::facade::PAINT_SLOTS];
    for (entry, color) in paint.iter_mut().zip(groups.iter().flat_map(|(c, _)| c)) {
        *entry = color.to_linear().to_vec4();
    }
    let mut made: HashMap<Option<AssetId<Image>>, Vec<_>> = HashMap::default();

    let mut building = Vec::with_capacity(groups.len() * PALETTE_SIZE as usize * CLASS_COUNT);
    let mut plain = Vec::with_capacity(groups.len() * PALETTE_SIZE as usize);
    for (colors, grain_district) in groups {
        for (slot, color) in colors.into_iter().enumerate() {
            // The same colour with nothing painted on it. Pushed here rather
            // than in a second loop, so the two lists cannot get out of step
            // with the addressing they share.
            plain.push(materials.add(StandardMaterial {
                base_color: color,
                perceptual_roughness: 0.94,
                ..default()
            }));
            // The grain is the district's, but how it is dressed — scale, and
            // whether it is turned — belongs to the palette slot, so a street
            // of one district is not a street of one photograph.
            let mut grain = super::facade::FacadeGrain::for_district(
                library,
                style,
                grain_district,
                slot,
                detail.clone(),
            );
            grain.settings.paint = paint;
            // The scan's colour map stands for the whole set: a set is trusted
            // equally wherever it is worn.
            let set = made
                .entry(grain.color.as_ref().map(Handle::id))
                .or_insert_with(|| {
                    FacadeClass::ALL
                        .iter()
                        .zip(&facades)
                        .map(|(&class, (base, emissive, surface, normal))| {
                            facades_out.add(super::facade::FacadeMaterial {
                                base: StandardMaterial {
                                    base_color_texture: Some(base.clone()),
                                    emissive_texture: Some(emissive.clone()),
                                    // Dark until dusk; `timeofday::light_windows`
                                    // drives it.
                                    emissive: LinearRgba::BLACK,
                                    metallic_roughness_texture: Some(surface.clone()),
                                    normal_map_texture: Some(normal.clone()),
                                    perceptual_roughness: 1.0,
                                    metallic: 1.0,
                                    ..default()
                                },
                                extension: grain.clone().for_class(class),
                            })
                        })
                        .collect()
                });
            building.extend(set.iter().cloned());
        }
    }
    let facade_materials = made.into_values().flatten().collect();

    // Painted stand-ins, made whether or not they end up used: the scanned
    // library decides per surface, and a set can be present for the pavement
    // and missing for the grass.
    // (See `concrete_slab` below for the two kerb/concrete materials.)
    let paving_texture = images.add(texture::paving());
    let paving_relief = images.add(texture::paving_normal());
    let grass_texture = images.add(texture::grass());

    let mut paving = Vec::with_capacity(GROUND_BUCKETS.len());
    let mut grass = Vec::with_capacity(GROUND_BUCKETS.len());
    for tiling in GROUND_BUCKETS {
        let uv_transform = Affine2::from_scale(Vec2::splat(tiling));

        let mut slabs = StandardMaterial {
            uv_transform,
            ..default()
        };
        match library.get(super::material::set::PAVEMENT) {
            Some(scanned) => {
                scanned.apply(&mut slabs);
                // And the joints between the slabs, which a normal map cannot
                // give at the angle a pavement is actually looked at: from
                // standing height the ground is grazing, and a grazing normal
                // map is a flat plane. One repeat of the maps covers about
                // `GROUND_TILE`, whichever bucket this is — that is what the
                // bucketing is for. See `ScannedSet::deepen`.
                scanned.deepen(&mut slabs, 0.016, GROUND_TILE);
            }
            None => {
                slabs.base_color = Color::srgb(0.50, 0.50, 0.52);
                slabs.base_color_texture = Some(paving_texture.clone());
                slabs.normal_map_texture = Some(paving_relief.clone());
                slabs.perceptual_roughness = 0.95;
            }
        }
        let (dry_color, dry_roughness) = (slabs.base_color, slabs.perceptual_roughness);
        let handle = materials.add(slabs);
        // Pavements soak like the road does. Grass does not — wet grass is
        // darker but no glossier, and the shine is the whole point here.
        wet.add(handle.clone(), dry_color, dry_roughness);
        paving.push(handle);

        let mut lawn = StandardMaterial {
            uv_transform,
            ..default()
        };
        match library.get(super::material::set::GRASS) {
            Some(scanned) => {
                scanned.apply(&mut lawn);
                // The same tint the world plain takes, and for the same reason
                // `ROOF_TINT` exists: `apply` leaves `base_color` white, so an
                // untinted scan is drawn at the photograph's own albedo. A park
                // that skipped this was a lime rectangle in a city that no
                // longer is one — see `ground::TURF_TINT`.
                lawn.base_color = super::ground::TURF_TINT;
            }
            None => {
                lawn.base_color = super::ground::TURF_PAINT;
                lawn.base_color_texture = Some(grass_texture.clone());
                lawn.perceptual_roughness = 1.0;
            }
        }
        grass.push(grounds.add(super::ground::GroundMaterial {
            base: lawn,
            // `patch`, via `Default`: a lawn is tens of metres across and its
            // variation has to be sized to it — see `world::ground`.
            extension: super::ground::GroundBreakup::default(),
        }));
    }

    // One per bucket. "Roofs are only ever seen from a distance, so one tiling
    // suits all" is what this said, and it is the one thing about a roof that
    // is not true from a rooftop or from the air — which is where a roof is
    // looked at. See [`ROOF_GRAIN`].
    let mut roofs = Vec::with_capacity(ROOF_BUCKETS.len());
    for tiling in ROOF_BUCKETS {
        let mut tar = StandardMaterial {
            uv_transform: Affine2::from_scale(Vec2::splat(tiling)),
            ..default()
        };
        match library.get(super::material::set::ROOF) {
            Some(scanned) => {
                scanned.apply(&mut tar);
                // The tint is not optional, and leaving it off was the single
                // loudest mistake in any aerial framing of this city. The scanned
                // set is pale gravel photographed in daylight, and `apply` leaves
                // the base colour at white — so every flat roof in the city came
                // out at fifty percent albedo. From above, a city of snow. A tar
                // and chippings roof is nearer twelve, which is what this is.
                tar.base_color = ROOF_TINT;
            }
            None => {
                tar.base_color = Color::srgb(0.38, 0.38, 0.40);
                tar.base_color_texture = Some(images.add(texture::roof()));
                tar.normal_map_texture = Some(images.add(texture::roof_normal()));
                tar.perceptual_roughness = 0.96;
            }
        }
        roofs.push(materials.add(tar));
    }

    CityAssets {
        // Normal mapping needs a tangent basis, and mikktspace is the one the
        // shader agrees with; hand-written tangents are how normal maps end up
        // lit from the wrong side on two faces out of six.
        unit_cube: meshes.add(with_tangents(unit_cube_mesh())),
        stone_cube: meshes.add(with_tangents(chamfered_cube_mesh(CHAMFER))),
        unit_quad: meshes.add(with_tangents(
            Plane3d::default().mesh().size(1.0, 1.0).build(),
        )),
        building,
        facade_materials,
        plain,
        roof: roofs,
        kerb: materials.add(concrete_slab(
            library,
            images,
            Color::srgb(0.50, 0.50, 0.51),
            KERB_TILING,
        )),
        park_kerb: materials.add(concrete_slab(
            library,
            images,
            Color::srgb(0.33, 0.31, 0.26),
            KERB_TILING,
        )),
        concrete: materials.add(concrete_slab(
            library,
            images,
            Color::srgb(0.50, 0.50, 0.51),
            Vec2::splat(7.0),
        )),
        // Brick, for the buildings that are honestly made of it. Landshut's
        // are: St. Martin is 1.86 million bricks and nineteen thousand tonnes
        // of them, and the reason it is worth its own material rather than a
        // tint on the concrete is that the whole point of the tower is the
        // colour it is against the sky.
        brick: materials.add(slab_of(
            library,
            images,
            super::material::set::BRICK_OLD,
            // A tint here *multiplies* the scan's own albedo, so it is not a
            // colour, it is a filter. The concrete beside it uses 0.5 grey and
            // comes out grey; brick red at the same luminance is about this.
            // At 0.46/0.24/0.18 -- a perfectly good brick red as a colour --
            // the tower came out near black, which is not Landshut, it is
            // Gotham.
            Color::srgb(0.78, 0.46, 0.36),
            Vec2::splat(9.0),
        )),
        paving,
        grass,
        // Eight sides, not four. A four-sided cone is a pyramid, and it
        // costs six triangles; the whole town has five spires between them,
        // and they are the landmarks every skyline framing is *of*. Eight
        // costs eight more triangles in the entire city and is what a
        // Bavarian church tower actually carries — an octagonal helm on a
        // square tower, with the diagonal faces set back over the corners.
        spire: meshes.add(with_tangents(
            Cone::new(1.0, 1.0).mesh().resolution(SPIRE_SIDES).build(),
        )),
    }
}

impl CityAssets {
    fn material_for(
        &self,
        district: District,
        quarter: Option<Quarter>,
        palette: u8,
        class: FacadeClass,
    ) -> (Handle<super::facade::FacadeMaterial>, MeshTag) {
        let slot = paint_slot(district, quarter, palette);
        let i = slot * CLASS_COUNT + class.index();
        (
            self.building[i.min(self.building.len() - 1)].clone(),
            MeshTag::new(slot as u32),
        )
    }

    /// The same colour as [`material_for`](Self::material_for), as plain paint.
    ///
    /// The facade material is an extension over a shader that paints windows
    /// on whatever it is put on, which is exactly right for a wall and exactly
    /// wrong for anything that is masonry and nothing else — a gable screen
    /// above the roof, for one. This is that wall's colour with no windows in
    /// it, on the same `group * PALETTE_SIZE + palette` addressing, so the two
    /// cannot drift apart.
    pub fn plain_for(
        &self,
        district: District,
        quarter: Option<Quarter>,
        palette: u8,
    ) -> Handle<StandardMaterial> {
        let i = paint_slot(district, quarter, palette);
        self.plain[i.min(self.plain.len() - 1)].clone()
    }

    /// Every facade material, for the day/night cycle to light up.
    pub fn building_materials(&self) -> &[Handle<super::facade::FacadeMaterial>] {
        &self.facade_materials
    }

    /// A patch of lawn or of paving, tiled to suit something this wide.
    ///
    /// The bucketing is `ground_bucket`'s: one material per tiling factor,
    /// picked so a slab comes out about `GROUND_TILE` across whatever it is
    /// stretched over.
    pub fn lawn(&self, extent: f32) -> Handle<super::ground::GroundMaterial> {
        self.grass[ground_bucket(extent).min(self.grass.len() - 1)].clone()
    }

    pub fn paving(&self, extent: f32) -> Handle<StandardMaterial> {
        self.paving[ground_bucket(extent).min(self.paving.len() - 1)].clone()
    }

    /// The kerb concrete, for structures that are honestly made of it.
    pub fn concrete(&self) -> Handle<StandardMaterial> {
        self.concrete.clone()
    }

    /// Fired brick, for the ones that are honestly made of *that*.
    pub fn brick(&self) -> Handle<StandardMaterial> {
        self.brick.clone()
    }

    /// The tarred-roof material for a surface this many metres across.
    ///
    /// Takes a size, because a fixed repeat count on a unit cube is a repeat
    /// that changes size with the building — see [`ROOF_GRAIN`].
    pub fn roof_material(&self, extent: f32) -> Handle<StandardMaterial> {
        self.roof[roof_bucket(extent)].clone()
    }

    /// The unit cone the church spires scale from.
    pub fn spire(&self) -> Handle<Mesh> {
        self.spire.clone()
    }

    /// The block paving tiled for a surface `extent` metres across — the
    /// garage decks wear the same slabs the block tops do.
    pub fn paving_for(&self, extent: f32) -> Handle<StandardMaterial> {
        self.paving[ground_bucket(extent)].clone()
    }
}

/// Spawns one block's pavement and buildings, tagged for streaming.
/// Everything spawning a block needs beyond the block itself.
///
/// A struct rather than five more positional arguments: the roofs need the
/// world seed to be reproducible and the level-of-detail scale to know how far
/// to draw, and threading those through as bare parameters was already the
/// point at which the call became unreadable.
pub struct BlockContext<'a> {
    pub assets: &'a CityAssets,
    pub roofs: &'a RoofKit,
    pub shells: &'a ShellKit,
    pub signs: &'a crate::world::signage::SignKit,
    pub lots: &'a crate::world::lots::LotKit,
    pub statues: &'a crate::world::statues::StatueKit,
    pub stadium: &'a crate::world::stadium::StadiumKit,
    pub interior: &'a crate::world::interior::InteriorKit,
    pub frontage: &'a crate::world::frontage::FrontageKit,
    pub plumes: &'a crate::world::plume::PlumeKit,
    pub gables: &'a crate::world::gable::GableKit,
    /// `None` only before the bank has landed — streaming simply spawns that
    /// chunk's emitters never, which resolves itself on the next re-entry.
    pub bank: Option<&'a crate::audio::bank::SoundBank>,
    /// `None` only before the figure and face kits have landed — an interior
    /// spawned that early simply opens without its staff.
    pub cast: Option<crate::world::interior::CastContext<'a>>,
    pub seed: u64,
    pub lod_scale: f32,
    pub style: CityStyle,
}

/// The site a generated block gives one of its buildings.
///
/// Which of the four sides fronts the street is decided here and nowhere else:
/// it is the one nearest the block's own perimeter, because that is the side
/// with a pavement under it. The gap on that side is also the apron the
/// frontage is allowed to furnish.
fn site_in(block: &Block, building: &Building) -> Site {
    use std::f32::consts::{FRAC_PI_2, PI};
    let footprint = building.footprint;
    // A building placed along a street already knows which way it looks, and
    // its footprint is its own frontage and depth rather than a rectangle on
    // the map. Nothing below applies to it.
    if let Some(yaw) = building.facing {
        return Site {
            centre: footprint.center(),
            span: footprint.size(),
            yaw,
            apron: super::citygen::SIDEWALK_WIDTH,
            district: block.district,
            quarter: block.quarter,
        };
    }
    let gaps = [
        footprint.min.x - block.area.min.x,
        block.area.max.x - footprint.max.x,
        footprint.min.y - block.area.min.y,
        block.area.max.y - footprint.max.y,
    ];
    let front = gaps
        .iter()
        .enumerate()
        .min_by(|a, b| a.1.total_cmp(b.1))
        .map(|(side, _)| side)
        .unwrap_or(3);
    let size = footprint.size();
    Site {
        centre: footprint.center(),
        // The span is in the site's own frame, so a building fronting ±X has
        // its frontage along Z and its depth along X.
        span: if front < 2 {
            Vec2::new(size.y, size.x)
        } else {
            size
        },
        yaw: match front {
            0 => -FRAC_PI_2,
            1 => FRAC_PI_2,
            2 => PI,
            _ => 0.0,
        },
        apron: gaps[front],
        district: block.district,
        quarter: block.quarter,
    }
}

/// Where one building stands, how big it is, and which way it looks.
///
/// The whole of what a building needs to know about the ground under it, and
/// the reason it is a type rather than five arguments: there are now two ways
/// to arrive at one. A generated block works out which of its four sides faces
/// the street and turns the building onto it; a real town read off
/// `world::atlas` has no blocks at all and hands the building the direction of
/// the street it was placed along. Everything downstream — the shells, the
/// sign, the doorway, the frontage, the gable, the chimney — takes a centre, a
/// span and a yaw, and has done all along.
#[derive(Debug, Clone, Copy)]
pub struct Site {
    pub centre: Vec2,
    /// Frontage across the street face, and depth back from it. In the site's
    /// own frame: `span.x` runs along the street whichever way the street runs.
    pub span: Vec2,
    /// The yaw that turns a mesh's +Z out towards the street.
    pub yaw: f32,
    /// Pavement between the front face and the kerb.
    pub apron: f32,
    pub district: District,
    pub quarter: Option<Quarter>,
}

impl Site {
    /// The way the front face looks.
    pub fn outward(&self) -> Vec2 {
        Vec2::new(self.yaw.sin(), self.yaw.cos())
    }

    /// A point `out` metres in front of the middle of the front face.
    pub fn in_front(&self, out: f32) -> Vec2 {
        self.centre + self.outward() * (self.span.y * 0.5 + out)
    }
}

pub fn spawn_block(commands: &mut Commands, ctx: &BlockContext, block: &Block, chunk: IVec2) {
    let assets = ctx.assets;
    let area = block.area;
    let center = area.center();
    let park = block.district == District::Park;

    // The kerb slab gets the collider: at 28cm it is a step the player walks up
    // onto, and without one they would stand sunk into it. One static box per
    // block is cheap.
    //
    // Only for a block that *is* a rectangle on the map. A real town's "block"
    // is one building and its `area` is the square its circumradius fits in —
    // a box up to root two too big, square to the map rather than to the house,
    // and therefore lying across whatever street the house happens to stand at
    // an angle to. Paving the whole of that put a kerb out in the carriageway
    // in front of every plot in Landshut. What such a building gets instead is
    // an apron cut to its own footprint and turned onto its own street, below.
    if block.paved {
        let size = area.size();
        commands.spawn((
            ChunkOf(chunk),
            Mesh3d(assets.unit_cube.clone()),
            MeshMaterial3d(if park {
                assets.park_kerb.clone()
            } else {
                assets.kerb.clone()
            }),
            Transform::from_xyz(center.x, SIDEWALK_HEIGHT * 0.5, center.y).with_scale(Vec3::new(
                size.x,
                SIDEWALK_HEIGHT,
                size.y,
            )),
            RigidBody::Static,
            Collider::cuboid(1.0, 1.0, 1.0),
        ));

        // The walking surface is a separate quad rather than the top of the
        // slab, so paving can tile at a metre or two while the kerb face beside
        // it stays plain concrete instead of a stack of squashed slabs.
        let bucket = ground_bucket((size.x + size.y) * 0.5);
        // A few millimetres proud of the slab, which is enough to settle the
        // depth test without being visible from standing height.
        let surface = (
            ChunkOf(chunk),
            Mesh3d(assets.unit_quad.clone()),
            Transform::from_xyz(center.x, super::layer::FOOTWAY, center.y)
                .with_scale(Vec3::new(size.x, 1.0, size.y)),
        );
        // Two spawns rather than one with the material chosen inside it: lawn
        // and paving are different material *types* now, and a component is
        // not a value you can pick between.
        if park {
            commands.spawn((surface, MeshMaterial3d(assets.grass[bucket].clone())));
        } else {
            commands.spawn((surface, MeshMaterial3d(assets.paving[bucket].clone())));
        }
    }

    // The ground behind a building, for a town that has no blocks.
    //
    // A generated block *is* a paved rectangle and everything inside it is
    // covered. A real town read off a map has no blocks at all — the buildings
    // line the streets and the middle is whatever is left — and the ground
    // under the whole world is the asphalt the roads are made of, so the middle
    // of every block came out as bare carriageway. Two thousand six hundred
    // buildings standing on a tarmac plain.
    //
    // Without the faces of the street network there is no way to know where a
    // block's inside *is*. What there is, is the knowledge that behind a
    // building is not road: it is a yard, a garden, the back of somebody's
    // house. So each building lays one down, and where two rows back onto each
    // other the yards meet in the middle and the block is covered.
    if !block.paved {
        for building in &block.buildings {
            let site = site_in(block, building);
            // One number for both the apron's depth slot and what the yard
            // behind it is made of, so a building's ground is decided once.
            let seed = rooftop::seed_for(ctx.seed, building.footprint);
            // The apron: the step the house stands on, cut to the house and
            // turned onto the house's own street. This is the block slab's job
            // done per building, and it is the only shape that can do it here —
            // a plot on a real map squares up to its street and therefore sits
            // at some arbitrary angle to the map, so anything axis-aligned that
            // covers it also covers a lane of somebody's carriageway.
            //
            // A hand's breadth proud all round, no more. In front it disappears
            // under the street's own pavement, which is laid at the same height
            // by `streetside::spawn_edge` and comes right up to the building
            // line; behind and beside it reads as the base course of a wall
            // meeting its yard.
            const APRON: f32 = 0.7;
            let slab = Vec3::new(
                site.span.x + APRON * 2.0,
                SIDEWALK_HEIGHT,
                site.span.y + APRON * 2.0,
            );
            // Up on the hill a landmark's apron sits on the plateau the
            // terrain raises under it — see `Building::ground`.
            commands.spawn((
                ChunkOf(chunk),
                Mesh3d(assets.unit_cube.clone()),
                MeshMaterial3d(assets.kerb.clone()),
                Transform::from_xyz(
                    site.centre.x,
                    building.ground + SIDEWALK_HEIGHT * 0.5,
                    site.centre.y,
                )
                .with_rotation(Quat::from_rotation_y(site.yaw))
                .with_scale(slab),
                RigidBody::Static,
                Collider::cuboid(1.0, 1.0, 1.0),
            ));
            commands.spawn((
                ChunkOf(chunk),
                Mesh3d(assets.unit_quad.clone()),
                MeshMaterial3d(assets.paving(site.span.x)),
                Transform::from_xyz(
                    site.centre.x,
                    // A slot of its own: an apron is seven tenths of a metre
                    // proud all round, so in a terrace every one of them
                    // overlaps both of its neighbours.
                    building.ground
                        + super::layer::FOOTWAY
                        + super::layer::slot(seed as u32, super::layer::FOOTWAY_SLOTS),
                    site.centre.y,
                )
                .with_rotation(Quat::from_rotation_y(site.yaw))
                .with_scale(Vec3::new(slab.x, 1.0, slab.z)),
                NotShadowCaster,
            ));
            // No yard quad behind it any more, and that is a reversal worth
            // writing down. There used to be one: a thirteen-metre slab of
            // lawn or paving laid behind every building, on the argument that
            // a real town read off a map has no blocks at all — the buildings
            // line the streets and the middle is whatever is left — and the
            // ground under the whole world is the asphalt the roads are made
            // of, so the middle of every block came out as bare carriageway.
            //
            // The second half of that stopped being true when the streetside
            // ground became grass with a town mask on it. This loop only ever
            // runs for an unpaved block, which is only ever a town read off a
            // map, and `ground.wesl` shades exactly that ground from exactly
            // that mask: the strip behind a pavement comes out as worn grit
            // broken with earth, at the scale a courtyard actually varies at.
            //
            // What the quads were still contributing was their *edges*. Two
            // thousand six hundred axis-aligned rectangles, each thirteen
            // metres deep with a razor boundary against the ground, stamped
            // one per building — which from any height is the single most
            // artificial thing in the picture and is a large part of what
            // "everything looks angular" was pointing at.
        }
    }

    for building in &block.buildings {
        spawn_building(commands, ctx, &site_in(block, building), building, chunk);
    }
    for vacant in &block.vacants {
        crate::world::lots::spawn_lot(commands, ctx.lots, ctx.signs, block, vacant, chunk);
    }
    if park {
        crate::world::statues::spawn(commands, ctx.statues, ctx.seed, block, chunk);
    }

    // The places that make a sound of their own. Emitters stream with the
    // block like everything else here; `audio::sfx::tend_emitters` decides
    // which few of them are actually audible.
    if let Some(bank) = ctx.bank {
        use crate::audio::sfx::{AmbienceEmitter, gain};
        let emitter = |commands: &mut Commands,
                       at: Vec2,
                       height: f32,
                       sound: &Handle<crate::audio::synth::SynthSound>,
                       loudness: f32| {
            // A place, not a player. What this block sounds like and how loud
            // it is, and nothing that costs the mixer anything: the sink is
            // `audio::sfx::tend_emitters`' to add, and it only adds a handful.
            // Handing one to every streamed block is what was stuttering the
            // sound.
            commands.spawn((
                ChunkOf(chunk),
                Transform::from_xyz(at.x, height, at.y),
                AmbienceEmitter {
                    gain: loudness,
                    sound: sound.clone(),
                },
            ));
        };

        if park {
            emitter(commands, center, 4.0, &bank.birdsong, gain::PARK_BIRDS);
        }
        // An industrial block hums as a block: the drone belongs to the
        // district, not to any one shed, so one emitter at the centre reads
        // as "this whole street works for a living".
        if block.district == District::Industrial {
            emitter(commands, center, 3.0, &bank.industry, gain::INDUSTRY);
        }
        // A quarter's tune hangs over its blocks the same way — this is the
        // zone-ambience variation RNG key 16 was reserved for, though it
        // turned out to need a wedge of geometry rather than a die roll.
        if let Some(quarter) = block.quarter {
            let air = match quarter {
                Quarter::Italia => &bank.mandolin,
                Quarter::Fernost => &bank.guzheng,
            };
            emitter(commands, center, 3.0, air, gain::QUARTER);
        }
        for building in &block.buildings {
            if building.kind == super::citygen::BuildingKind::Restaurant {
                emitter(
                    commands,
                    building.footprint.center(),
                    2.2,
                    &bank.chatter,
                    gain::CHATTER,
                );
            }
            // The bowl roars. The same recording the demos march under —
            // a crowd is a crowd; only the occasion differs.
            if building.kind == super::citygen::BuildingKind::Stadium {
                emitter(
                    commands,
                    building.footprint.center(),
                    6.0,
                    &bank.uproar,
                    gain::STADIUM,
                );
            }
        }
        for vacant in &block.vacants {
            match vacant.purpose {
                super::citygen::VacantUse::GasStation => emitter(
                    commands,
                    vacant.rect.center(),
                    2.5,
                    &bank.forecourt,
                    gain::FORECOURT,
                ),
                // Ball height, roughly: the dribble should come off the
                // tarmac, not hover over the fence.
                super::citygen::VacantUse::Court => emitter(
                    commands,
                    vacant.rect.center(),
                    1.2,
                    &bank.court,
                    gain::COURT,
                ),
                // A market sounds like a restaurant with the walls removed,
                // which is what it is.
                super::citygen::VacantUse::Market => emitter(
                    commands,
                    vacant.rect.center(),
                    2.0,
                    &bank.chatter,
                    gain::CHATTER,
                ),
                _ => {}
            }
        }
    }
}

/// Which shell a building wears: which balconies, and which phase the awnings
/// over its shopfronts run in.
///
/// A style with no balconies has no roll to take — every wall in it is the
/// bare one — which is fine for a shell and was not fine for everything else
/// that was reading this number. See [`plaque_variant`].
fn shell_variant(seed: u64, style: CityStyle) -> u32 {
    if style.balconies() {
        (seed >> 19) as u32
    } else {
        shell::BARE
    }
}

/// Which of its kind's plaques a building hangs over the door.
///
/// Its own slice of the seed, bit 45 up — 19 is the shell's, 27 the advert's
/// appetite, 33 the advert's own pick and 41 the wall it hangs on.
fn plaque_variant(seed: u64) -> u32 {
    (seed >> 45) as u32
}

fn spawn_building(
    commands: &mut Commands,
    ctx: &BlockContext,
    site: &Site,
    building: &Building,
    chunk: IVec2,
) {
    let district = site.district;
    let assets = ctx.assets;
    let size = site.span;
    let center = site.centre;
    let height = building.height;
    // Where this building's ground floor starts: the pavement, or up on the
    // hill the plateau the terrain holds under a landmark kept there. Every
    // y below is written off this rather than off the kerb, which is the
    // whole of what `Building::ground` asks of a spawner.
    let floor = SIDEWALK_HEIGHT + building.ground;
    // A building up on the hill keeps its walls and its roof and nothing
    // that assumes a street: no doorway to walk in through, nothing put out
    // on a pavement it does not have, no poster for traffic that never
    // passes.
    let uphill = building.ground > 0.0;
    // And one part of a mapped building keeps its walls and nothing a
    // building has exactly one of — see `Building::annex`. Everything below
    // that is gated on this was, before it existed, being done once per
    // rectangle the bake cut the polygon into.
    let annex = building.annex;
    // A sliver is narrower than a room. The bake carves a polygon into
    // rectangles largest first and what is left along a wobbly wall is a
    // jog two metres deep — 490 of the 4672 parts of Landshut have a side
    // under three metres and 156 are at the bake's 1.5 m floor. It is a
    // wall, so it keeps its wall; it is not a wing, so it does not grow a
    // ridge of its own out of the side of the roof next to it, and nothing
    // is hung on it that belongs on a frontage.
    let sliver = annex && size.x.min(size.y) < SLIVER;
    // Nor a shopfront. What stands on the hill is the castle — Trausnitz is
    // a ring of whitewashed wings round two courtyards — and a wing drawn as
    // a parade of shops with flats over them, in whatever pastel its palette
    // roll gave it, was the one thing in the aerial framing that said
    // "generated". A house facade is the plainest window grid there is, and
    // the cream slot is the render with nothing stirred into it.
    let class = if uphill {
        FacadeClass::House
    } else {
        // Counted storeys where somebody counted them. Not at the price of a
        // door: a house of two storeys has no shopfront to walk in through, so
        // an inn or a shop that low keeps the class its height gives it.
        building
            .portrait
            .storeys
            .and_then(|storeys| FacadeClass::for_storeys(storeys, height))
            .filter(|class| class.has_shopfronts() || !building.kind.enterable())
            .unwrap_or(FacadeClass::for_height(height))
    };
    let palette = if uphill {
        CASTLE_PALETTE
    } else {
        building.palette
    };

    // One seed for everything about this building's roof, derived from where it
    // stands. Chunks regenerate on re-entry, so anything keyed on spawn order
    // would give the same building a different roof each time.
    let seed = rooftop::seed_for(ctx.seed, building.footprint);
    let parapet = rooftop::parapet(seed, class);

    // Which way is out. Worked out by whoever built the site — a block picks
    // the side nearest its own perimeter, a street picks the street — and
    // agreed on here once, because four things hang off it: the sign, the
    // doorway, the room behind the doorway, and everything `frontage` puts on
    // the pavement.
    let yaw = site.yaw;
    let apron = site.apron;

    // The wall, at three levels of detail. All three carry the same transform
    // and the same material, and `use_aabb: false` measures from the entity's
    // origin, so all three measure the same distance and hand over to one
    // another on precisely the same metre — which is what Bevy needs before it
    // will dither one into the next instead of blinking between them.
    //
    // The tag is the colour. A wall spawned without it is painted slot zero.
    let (material, paint) = assets.material_for(district, site.quarter, palette, class);
    let (near, far) = shell::ranges(ctx.lod_scale);
    // Which balconies and which awnings, from the building's own seed rather
    // than from a counter, for the same reason its roof is — unless the town
    // has no balconies, in which case the bare wall.
    let variant = shell_variant(seed, ctx.style);
    // Which of the kind's plaques the shop over the door hangs, off its own
    // bits of the building's own seed.
    //
    // Its own bits, and that is the whole of this: the plaque used to be the
    // shell variant, on the reasoning that one roll is cheaper than two. But
    // the shell variant is not a roll in a town with no balconies — the line
    // above pins it to `shell::BARE`, which is the number 2 — so in Landshüpf
    // every signed building in the city hung plaque number two of its kind's
    // list, forever. Twelve supermarket names and every supermarket in the
    // town was the FRISCHE-ECK; thirteen restaurants and all of them the
    // GASTHAUS ZUR BEULE; eighteen hotels and one HOTEL WEICHE LANDUNG on
    // every corner. A dial about balconies was quietly deciding what the
    // shops were called.
    //
    let plaque = plaque_variant(seed);
    // A quarter picks its restaurants' chain for them: every dining room in
    // Klein-Neapel is the Pizzeria, every one in the Fernost-Viertel is the
    // Wok — which is how real quarters advertise themselves, one cuisine
    // repeated until it is a neighbourhood. Only the sign is forced; the
    // shell variant stays the building's own, so the street still varies.
    let sign_variant = match (site.quarter, building.kind) {
        (Some(Quarter::Italia), super::citygen::BuildingKind::Restaurant) => 1,
        (Some(Quarter::Fernost), super::citygen::BuildingKind::Restaurant) => 3,
        _ => plaque,
    };

    // An enterable kind gets the shell with the doorway carved into its +Z
    // face — so the whole wall stack is turned to put +Z on the front, with
    // the scale axes swapped to match. A plain building keeps the unrotated
    // transform it always had; rotating it too would be free, but a diff
    // that moves every wall in the city to open a few doors is not.
    let door_shell = if building.kind.enterable() && !uphill && !annex {
        ctx.shells.door(class, variant)
    } else {
        None
    };
    // The site's frame is already the building's: `span.x` runs along the
    // street face and `span.y` back from it, whichever compass direction that
    // happens to be.
    let (frontage, throat) = (size.x, size.y);
    // The parking garage is not a facade with an inside implied — it has no
    // facade at all. Its whole structure comes from `world::garage`, plus
    // the sign over its mouth, and nothing else of a building's anatomy
    // applies: no shells, no roof slab, no plinth, no rooftop clutter.
    // The stadium owns its whole structure: bowl, stands, crowd, wave.
    //
    // So do the church, the gate, the tower and the garage below, and that is
    // precisely why an *annex* of one of them is not drawn at all. A second
    // nave beside the first is not a transept, a second bowl is not a stand,
    // and a plain box carrying a gate's other half would be the one thing
    // `world::gate` exists to keep off a carriageway. The principal part
    // already raises the whole structure, which is what these kinds mean.
    if annex && building.kind.owns_its_structure() {
        return;
    }
    if building.kind == super::citygen::BuildingKind::Stadium {
        super::stadium::spawn(
            commands,
            assets,
            ctx.stadium,
            seed,
            center,
            building.ground,
            frontage,
            throat,
            yaw,
            chunk,
        );
        hang_sign(
            commands,
            ctx,
            building,
            sign_variant,
            site,
            yaw,
            frontage,
            floor + 4.6,
            chunk,
        );
        return;
    }
    // The gate owns its whole structure too, and for one reason the others do
    // not have: what it mostly is, is a hole. See `world::gate`.
    if building.kind == super::citygen::BuildingKind::Gate {
        super::gate::spawn(
            commands,
            assets,
            center,
            building.ground,
            frontage,
            throat,
            building.height,
            yaw,
            chunk,
        );
        return;
    }
    // A wall tower is masonry with a pointed cap, not a thin office block:
    // drawn through the facade classes, a twenty-metre tower five metres
    // square came out as a Midrise with a window on every storey, and the
    // seven of them up on the Hofberg read as a business park. The brick the
    // churches are built of, a box, and a pyramid of tile.
    if building.kind == super::citygen::BuildingKind::Tower {
        let brick = assets.brick();
        commands.spawn((
            ChunkOf(chunk),
            Mesh3d(assets.stone_cube.clone()),
            MeshMaterial3d(brick.clone()),
            Transform::from_xyz(center.x, height * 0.5 + floor, center.y)
                .with_rotation(Quat::from_rotation_y(yaw))
                .with_scale(Vec3::new(frontage, height, throat)),
            RigidBody::Static,
            Collider::cuboid(1.0, 1.0, 1.0),
            dead_wall(),
        ));
        let cap = super::roof::Pitch::plain(true, frontage, throat, height);
        super::roof::spawn(
            commands,
            ctx.gables,
            &brick,
            seed,
            super::roof::Rolls::from_seed(seed).age,
            center,
            yaw,
            height + floor,
            &cap,
            chunk,
            ctx.lod_scale,
        );
        // A tower says nothing in an invented city — it was there six hundred
        // years before anybody thought a building should have a name on it,
        // and `plaques_for` gives it none. A tower the map names is a
        // different matter: the Hungerturm, the Falkenturm and the Münzturm
        // are half of why anybody walks up the Hofberg, and an unlabelled
        // brick box is not one of them.
        if building.name.is_some() {
            hang_sign(
                commands,
                ctx,
                building,
                sign_variant,
                site,
                yaw,
                frontage,
                floor + (height * 0.22).clamp(2.6, 4.2),
                chunk,
            );
        }
        return;
    }
    // The church replaces its box the same way the garage does: the whole
    // structure comes from `world::church`, plus the sign on the nave. The
    // cathedral is the same anatomy at postcard scale.
    if matches!(
        building.kind,
        super::citygen::BuildingKind::Church | super::citygen::BuildingKind::Cathedral
    ) {
        let nave = super::church::spawn(
            commands,
            assets,
            center,
            building.ground,
            frontage,
            throat,
            height,
            // A church read off a map carries its measured tower; one the
            // zoning pass stamped carries a claim. `Building::facing` is only
            // ever set by the atlas, so it is also what says which this is.
            building.facing.map(|_| height),
            yaw,
            building.kind == super::citygen::BuildingKind::Cathedral,
            chunk,
        );
        // And what is behind the door, where the church came out big enough
        // to have one. Ordered from here rather than from `church::spawn` for
        // the same reason the shops are: the structure is one decision and
        // the room inside it is another, and `world::interior` owns the
        // second one for every kind that has it.
        if let Some(nave) = nave {
            crate::world::interior::spawn(
                commands,
                ctx.interior,
                ctx.cast.as_ref(),
                building.kind,
                &crate::world::interior::Doorframe {
                    center: nave.center,
                    yaw,
                    width: nave.width,
                    depth: nave.depth,
                    height,
                    class,
                    clear: nave.clear,
                    head: nave.head,
                    opening: nave.opening,
                    ground: building.ground,
                },
                seed,
                chunk,
                ctx.lod_scale,
            );
        }
        hang_sign(
            commands,
            ctx,
            building,
            sign_variant,
            site,
            yaw,
            // The board hangs on the tower, which is much narrower than the
            // footprint — the same clamp the tower's own side length uses.
            (frontage * 0.32).min(5.5),
            floor + 3.9,
            chunk,
        );
        return;
    }
    if building.kind == super::citygen::BuildingKind::ParkingGarage {
        super::garage::spawn(
            commands,
            assets,
            center,
            building.ground,
            frontage,
            throat,
            height,
            yaw,
            chunk,
        );
        hang_sign(
            commands,
            ctx,
            building,
            sign_variant,
            site,
            yaw,
            frontage,
            floor + 3.6,
            chunk,
        );
        return;
    }

    // What this building has put out on the pavement. After the early returns
    // above on purpose: a stadium, a church and a parking garage each own their
    // whole structure, and none of them keeps geraniums.
    //
    // The outward direction is derived from the same yaw the shell is turned
    // by rather than from `front` a second time, so the pipe cannot end up down
    // the back of a building whose door faces the street.
    let outward = Vec2::new(yaw.sin(), yaw.cos());
    // Nor on a jog in the wall: a downpipe, a window box and a roller shutter
    // on a two-metre recess are a frontage's worth of clutter hung on
    // something that is not a frontage.
    if !uphill && !sliver {
        super::frontage::spawn(
            commands,
            ctx.frontage,
            ctx.seed,
            ctx.lod_scale,
            building,
            class,
            center + outward * (throat * 0.5),
            outward,
            frontage,
            apron,
            chunk,
        );
    }

    // Every box this building is made of stands on one frame: centred on the
    // site, and turned onto the street if it has one to be turned onto.
    //
    // Two reasons to turn, and they are not the same reason. An enterable
    // building must, because the doorway is carved into its +Z face and the
    // face has to be the front. A building placed along a real street must,
    // because its street runs at whatever angle it runs at: it was the *only*
    // thing left square to the map while its gable, its sign, its doorway and
    // its geraniums were all turned onto the street, so every Altstadt house
    // wore its roof at a different angle from its walls and shouldered its
    // corners out into the carriageway.
    //
    // A generated block's plain buildings keep the unrotated transform they
    // always had. Their streets run north-south and east-west, so turning them
    // would be geometrically free — but it re-maps which face of a shell mesh
    // looks at which street, and that is a diff across every wall in the city
    // buying nothing.
    let turned = door_shell.is_some() || building.facing.is_some();
    let stand = |y: f32, scale: Vec3| {
        let at = Transform::from_xyz(center.x, y, center.y).with_scale(scale);
        match turned {
            true => at.with_rotation(Quat::from_rotation_y(yaw)),
            false => at,
        }
    };
    // `frontage` and `throat` are `size.x` and `size.y` — the site's own frame,
    // which is the frame this box is scaled in whichever way it is turned.
    let wall = stand(height * 0.5 + floor, Vec3::new(frontage, height, throat));

    commands.spawn((
        ChunkOf(chunk),
        Mesh3d(
            door_shell
                .clone()
                .unwrap_or_else(|| ctx.shells.get(class, shell::Detail::Full, variant)),
        ),
        MeshMaterial3d(material.clone()),
        paint.clone(),
        wall,
        VisibilityRange {
            start_margin: 0.0..0.0,
            end_margin: shell::handover(near),
            use_aabb: false,
        },
    ));
    commands.spawn((
        ChunkOf(chunk),
        Mesh3d(ctx.shells.get(class, shell::Detail::Coarse, variant)),
        MeshMaterial3d(material.clone()),
        paint.clone(),
        wall,
        VisibilityRange {
            start_margin: shell::handover(near),
            end_margin: shell::handover(far),
            use_aabb: false,
        },
    ));
    // Where this building's ground floor throws its light after dark.
    //
    // Every class but the house has a shopfront on its ground storey — that is
    // what `texture::facade` paints and what `light_windows` lights — so every
    // one of them should be putting a wash on the pavement in front of it. Only
    // a handful of buildings are enterable, so hanging this off the interiors
    // lit about one shop in twenty and the street stayed black.
    //
    // A marker and nothing else. `world::streetlights` keeps a small pool of
    // real lights and moves it to whichever of these are nearest; a light per
    // building would be several hundred in a district, almost all of them
    // behind the camera.
    //
    // Once per building, for the same reason the sign is: the pool is small
    // and the six wings of a palace claiming six of its slots is six shops on
    // the street left dark. And a jog in a wall would put its marker at a
    // metre and a bit out from its own two-metre middle, which is inside the
    // mass of the part next to it — a point light in a wall.
    if class != FacadeClass::House && !uphill && !annex {
        let outward = Quat::from_rotation_y(yaw) * Vec3::Z;
        let position = Vec3::new(center.x, floor, center.y)
            + outward * (throat * 0.5 + 1.1)
            + Vec3::Y * crate::world::interior::SPILL_HEIGHT;
        commands.spawn((
            ChunkOf(chunk),
            crate::world::interior::Shopfront {
                outward: outward.xz(),
            },
            crate::world::interior::PlaceId::at(position),
            Transform::from_translation(position),
        ));
    }

    // The plain box — and, for a sealed building, the collider with it,
    // deliberately on the level of detail that is never culled by *distance*,
    // only by being close. A visibility range hides a mesh and does not touch
    // its collider, so the building stays solid at every distance; putting it
    // anywhere else would work today and break the first time these ranges
    // are reordered.
    let mut far_box = commands.spawn((
        ChunkOf(chunk),
        Mesh3d(assets.stone_cube.clone()),
        MeshMaterial3d(material),
        paint,
        wall,
        VisibilityRange {
            start_margin: shell::handover(far),
            end_margin: f32::INFINITY..f32::INFINITY,
            use_aabb: false,
        },
    ));
    if door_shell.is_none() {
        // Unit cube: Avian scales it by the transform above.
        far_box.insert((
            RigidBody::Static,
            Collider::cuboid(1.0, 1.0, 1.0),
            dead_wall(),
        ));
    } else {
        // An enterable building cannot be a scaled cube: its collider needs a
        // doorway. The compound stands on its own unscaled entity — its
        // plates are metric, and scaling them by the transform would turn
        // the door gap into a fraction of whatever the building measures.
        commands.spawn((
            ChunkOf(chunk),
            RigidBody::Static,
            enterable_collider(class, frontage, throat, height),
            dead_wall(),
            Transform::from_xyz(center.x, SIDEWALK_HEIGHT, center.y)
                .with_rotation(Quat::from_rotation_y(yaw)),
        ));
        crate::world::interior::spawn(
            commands,
            ctx.interior,
            ctx.cast.as_ref(),
            building.kind,
            &crate::world::interior::Doorframe {
                center,
                yaw,
                width: frontage,
                depth: throat,
                height,
                class,
                // A shopfront's glass is the opening: it runs to the ceiling,
                // so the room's clear height and the way in are one number.
                clear: shell::door_head(class, height),
                head: shell::door_head(class, height),
                opening: shell::door_width(class, frontage),
                ground: building.ground,
            },
            seed,
            chunk,
            ctx.lod_scale,
        );
    }

    // What goes on top. The style decides — a screened gable in the old
    // town, a plain pitch in the suburbs, a hip on the bigger blocks, a slab
    // on the rest — from what the building is and where it stands, and the
    // map overrides it where the map knows. Rolled from the building's own
    // seed like everything else about its roof, so a chunk walked back into
    // keeps the same skyline; and the screen roll is the expression it
    // always was, so the screened houses are the ones that were screened.
    //
    // The core ring is the old town: on a real map `streetside::district_at`
    // hands out `Downtown` and `Midtown` inside it and nothing else does.
    let storey = height / class.grid().1;
    let core = matches!(district, District::Downtown | District::Midtown);
    let rolls = super::roof::Rolls::from_seed(seed);
    let roof = if sliver {
        // The one override of the roof rule, and it is about geometry rather
        // than about taste: what stands over a jog in a wall is the roof of
        // the building the jog is in. A ridge of its own — which the map's
        // own `roof:shape` asks for, because the tag is on the whole polygon
        // and the bake copies it onto every part — comes out as a two-metre
        // gable growing sideways out of a forty-metre one.
        super::roof::Roof::Flat
    } else {
        super::roof::decide(
            ctx.style.roofs(),
            class,
            building.kind,
            core,
            building.roof,
            building.portrait.front,
            rolls,
        )
    };
    let wall = assets.plain_for(district, site.quarter, palette);
    let pitch = match roof {
        super::roof::Roof::Flat => None,
        super::roof::Roof::Screened => Some(super::gable::spawn(
            commands,
            ctx.gables,
            &wall,
            seed,
            building.portrait,
            center,
            frontage,
            throat,
            height,
            storey,
            height + floor,
            yaw,
            chunk,
            ctx.lod_scale,
        )),
        super::roof::Roof::Gabled | super::roof::Roof::Hipped => {
            let pitch = if building.portrait.front == Some(super::citygen::Front::Gable) {
                super::roof::Pitch::gable_on(frontage, throat, height)
            } else {
                super::roof::Pitch::plain(
                    roof == super::roof::Roof::Hipped,
                    frontage,
                    throat,
                    height,
                )
            };
            super::roof::spawn(
                commands,
                ctx.gables,
                &wall,
                seed,
                rolls.age,
                center,
                yaw,
                height + floor,
                &pitch,
                chunk,
                ctx.lod_scale,
            );
            Some(pitch)
        }
    };

    // The oriel of a house known to have one and no screen to hang it under;
    // a screened house hangs its own.
    if building.portrait.oriel == Some(true) && roof != super::roof::Roof::Screened {
        super::gable::hang_oriel(
            commands,
            ctx.gables,
            &wall,
            seed,
            center,
            frontage,
            throat,
            height,
            height + floor,
            yaw,
            chunk,
            ctx.lod_scale,
        );
    }

    // And whether anybody has a fire going. On the roof rather than in front
    // of the building, so it is `plume`'s business and not the frontage's, but
    // spawned from the same place for the same reason: this is where a
    // building's own seed, height and footprint are all in scope at once.
    //
    // After the roof rather than before it, which is a fix and not a tidy-up.
    // A stack was being stood on the top of the *wall*, and on a pitched roof
    // the wall top is the eaves — so every chimney in the Altstadt was buried
    // in the tiles it was supposed to be coming out of. It needs to know how
    // far the ridge stands above that, and the only thing that knows is the
    // roof, which is drawn from the building's own seed.
    super::plume::maybe_chimney(
        commands,
        ctx.plumes,
        ctx.seed,
        building,
        class,
        center,
        size,
        yaw,
        pitch.as_ref(),
        chunk,
        &super::plume::draw_range(ctx.lod_scale),
    );

    // A capping slab, slightly oversailing the walls. It hides the windowed top
    // face of the cube, and the overhang reads as a parapet from street level —
    // which is most of what stops a box looking like a box. Visual only: the
    // wall collider already reaches this high.
    //
    // Its proportions come from the building's own seed rather than from a
    // constant. That costs nothing — the slab was already an entity with its
    // own transform — and it is the only variation in the roofline that still
    // reads from a kilometre up, where the clutter below is sub-pixel.
    //
    // Not under a pitch: the roof is the lid there, and a parapet slab inside
    // a pitched roof is a slab sticking out of its eaves.
    if pitch.is_none() {
        commands.spawn((
            ChunkOf(chunk),
            Mesh3d(assets.stone_cube.clone()),
            MeshMaterial3d(assets.roof_material(size.x.max(size.y))),
            stand(
                height + floor + parapet.thickness * 0.5,
                Vec3::new(
                    frontage + parapet.overhang * 2.0,
                    parapet.thickness,
                    throat + parapet.overhang * 2.0,
                ),
            ),
        ));
    }

    // The plinth course. Shares the kerb material on purpose — the base of a
    // building and the kerb in front of it are the two things at street level
    // that take the most abuse, and in most cities they are the same stone.
    // Not on an enterable building: a course wrapping all four walls would
    // bar the doorway with sixty centimetres of stone, and a shopfront meets
    // the pavement glass-to-ground anyway.
    let plinth_draw = (PLINTH_RANGE * ctx.lod_scale).max(1.0);
    if door_shell.is_none() {
        commands.spawn((
            ChunkOf(chunk),
            Mesh3d(assets.stone_cube.clone()),
            MeshMaterial3d(assets.kerb.clone()),
            stand(
                floor + PLINTH_HEIGHT * 0.5,
                Vec3::new(
                    frontage + PLINTH_PROUD * 2.0,
                    PLINTH_HEIGHT,
                    throat + PLINTH_PROUD * 2.0,
                ),
            ),
            VisibilityRange {
                start_margin: 0.0..0.0,
                end_margin: (plinth_draw * 0.9)..plinth_draw,
                use_aabb: false,
            },
            // The wall behind it casts the same shadow from the same place. A
            // second caster eleven centimetres in front buys nothing and costs
            // a pass over every building in the city.
            NotShadowCaster,
        ));
    }

    // The sign, for any kind that hangs one, centred on the fascia band the
    // facade painter reserves over the ground storey. Once per building, not
    // once per part: the four wings of the one hotel in the Altstadt were
    // advertising four different hotels, because the plaque is picked by the
    // part's own seed and each part has its own.
    if !annex {
        hang_sign(
            commands,
            ctx,
            building,
            sign_variant,
            site,
            yaw,
            frontage,
            floor + storey * 0.875,
            chunk,
        );
    }

    // An advertising poster on a blind side wall, for the anonymous kinds
    // only. A supermarket advertising over its own sign is clutter; a block
    // of flats renting its gable out is a business model. Placement comes
    // off the building's own seed like everything else about it, from bits
    // the roof and the sign variant are not already using.
    use super::citygen::BuildingKind;
    if matches!(
        building.kind,
        BuildingKind::Apartments | BuildingKind::Offices
    ) && height >= 12.0
        && !uphill
        && !annex
        && (seed >> 27) & 0b111 < ctx.style.advert_appetite()
    {
        let (mesh, material, poster) = ctx.signs.advert((seed >> 33) as u32);
        // A blind wall is one of the two perpendicular to the front, and one
        // seed bit picks which. Expressed as a quarter turn off the site's own
        // yaw rather than as a compass side, so it lands on the right wall of
        // a building standing at any angle to anything.
        let hand = if (seed >> 41) & 1 == 0 { 1.0f32 } else { -1.0 };
        let side_yaw = yaw + hand * std::f32::consts::FRAC_PI_2;
        // The flank the poster goes on is `span.y` long, because that is the
        // side of the building the front is not.
        let fit = (size.y * 0.55 / poster.x)
            .min(height * 0.38 / poster.y)
            .min(1.0);
        if fit > 0.45 {
            let along = Vec2::new(side_yaw.sin(), side_yaw.cos());
            let at = center + along * (size.x * 0.5 + 0.14);
            let poster_draw = (crate::world::signage::RANGE * ctx.lod_scale).max(1.0);
            commands.spawn((
                ChunkOf(chunk),
                Mesh3d(mesh.clone()),
                MeshMaterial3d(material.clone()),
                Transform::from_xyz(at.x, floor + height * 0.6, at.y)
                    .with_rotation(Quat::from_rotation_y(side_yaw))
                    .with_scale(Vec3::splat(fit)),
                VisibilityRange {
                    start_margin: 0.0..0.0,
                    end_margin: (poster_draw * 0.9)..poster_draw,
                    use_aabb: false,
                },
                NotShadowCaster,
            ));
        }
    }

    // The painted ground storey, for the sealed civic kinds: fire-station
    // roller doors, the town hall's pilasters, the taped-shut police door,
    // the barracks gate. A quad stretched across the front face, standing
    // just proud of the wall — under the sign, over the shop glass the
    // class would otherwise paint there. It clears the plinth's band by
    // starting above it, and stops under the fascia the sign hangs on.
    if let Some((mesh, material)) = ctx.signs.frontage(building.kind).filter(|_| !annex) {
        let at = site.in_front(0.14);
        let foot = floor + PLINTH_HEIGHT + 0.02;
        let top = floor + storey * texture::FASCIA.0 - 0.05;
        let strip = (top - foot).max(1.2);
        let sign_draw = (crate::world::signage::RANGE * ctx.lod_scale).max(1.0);
        commands.spawn((
            ChunkOf(chunk),
            Mesh3d(mesh.clone()),
            MeshMaterial3d(material.clone()),
            Transform::from_xyz(at.x, foot + strip * 0.5, at.y)
                .with_rotation(Quat::from_rotation_y(yaw))
                .with_scale(Vec3::new(frontage * 0.96, strip, 1.0)),
            VisibilityRange {
                start_margin: 0.0..0.0,
                end_margin: (sign_draw * 0.9)..sign_draw,
                use_aabb: false,
            },
            NotShadowCaster,
        ));
    }

    // And what accumulated on the deck. Sits on top of the slab, so nothing is
    // buried in it and nothing floats over it — and not at all under a pitch,
    // which has no deck and would carry its air handling inside its own
    // rafters.
    // Nor on a sliver: a two-metre deck does not carry an air handler, and
    // its plan is the wrong shape to lay one out on.
    if pitch.is_some() || sliver {
        return;
    }
    rooftop::spawn(
        commands,
        ctx.roofs,
        ChunkOf(chunk),
        center,
        height + floor + parapet.thickness,
        // The plan is in the footprint's axes, and for a building placed along
        // a street the footprint is measured in the site's frame — so the deck
        // turns with the walls. A generated block's footprint is already a
        // rectangle on the map and its clutter stays where it was.
        building.facing.unwrap_or(0.0),
        &rooftop::plan(seed, building.footprint, class),
        ctx.lod_scale,
    );
}

/// Hangs a building's sign on its front face, `fascia` metres up, scaled
/// down if the board would outgrow the wall it is bolted to. It goes on the
/// face nearest the block perimeter — the side the lot fronts, which is the
/// side with a pavement under it — the same front the doorway and the room
/// behind it chose.
#[allow(clippy::too_many_arguments)]
fn hang_sign(
    commands: &mut Commands,
    ctx: &BlockContext,
    building: &Building,
    variant: u32,
    site: &Site,
    yaw: f32,
    frontage: f32,
    fascia: f32,
    chunk: IVec2,
) {
    // What the map calls it, where the map calls it anything, and the kind's
    // own plaque otherwise.
    //
    // The generic plaques are written for an invented city: every church in it
    // is SANKT BOING and every civic building is RATHAUS, BITTE ZIEHEN SIE EINE
    // NUMMER. That is the joke, and the one place it reads as a mistake rather
    // than as a joke is on a building somebody can look up — Landshut's six
    // town-hall-shaped buildings are a palace, a ministry and three courts, and
    // not one of them is the Rathaus.
    let Some((mesh, material, board)) = building
        .name
        .and_then(|name| ctx.signs.landmark(name))
        .or_else(|| ctx.signs.get(building.kind, variant))
    else {
        return;
    };
    // Out in front of the middle of the face, whichever way the face looks.
    // This used to be a four-way match on which side of an axis-aligned
    // footprint fronted the street, which is a question a building on a curved
    // street cannot answer.
    let at = site.in_front(crate::world::signage::PROUD);
    let fit = (frontage * 0.8 / board.x).min(1.0);
    let sign_draw = (crate::world::signage::RANGE * ctx.lod_scale).max(1.0);
    commands.spawn((
        ChunkOf(chunk),
        Mesh3d(mesh.clone()),
        MeshMaterial3d(material.clone()),
        Transform::from_xyz(at.x, fascia, at.y)
            .with_rotation(Quat::from_rotation_y(yaw))
            .with_scale(Vec3::splat(fit)),
        VisibilityRange {
            start_margin: 0.0..0.0,
            end_margin: (sign_draw * 0.9)..sign_draw,
            use_aabb: false,
        },
        // The wall behind it casts the same shadow from the same place.
        NotShadowCaster,
    ));
}

/// What a building's wall gives back when something hits it: nothing.
///
/// Walls are the one thing in this city that is not rubber. Brushing a facade
/// at a sprint flung the player back across the pavement, which read as
/// nagging rather than comedy — the bounces worth having are the ground under
/// a launch and body against body, and both keep the city's restitution.
/// `Min` outranks the world's `Average` (see `world::rubber`), so the zero
/// actually wins the contact.
///
/// A car loses the solver's half of its rebound off a wall too, and keeps the
/// half that was always the joke: `vehicle::impact::fling` still throws it
/// back. A wall is masonry only — a parking deck, a terrace of stands, a
/// table in a shop are things to land on and keep the rubber.
pub fn dead_wall() -> Restitution {
    Restitution::new(0.0).with_combine_rule(CoefficientCombine::Min)
}

/// The collider for a building the player can walk into, in the door frame:
/// `x` across the front, `+z` towards the street, `y` up from the pavement.
///
/// Six plates instead of one scaled cube: the back and side walls, the two
/// front segments either side of the doorway, and one slab covering
/// everything above the door head — which seals the room's ceiling and keeps
/// the upper storeys solid against airborne traffic in a single shape. The
/// gap between the front segments is `shell::door_width`, the same number the
/// doored shell carved out — that agreement is the whole contract.
fn enterable_collider(class: FacadeClass, width: f32, depth: f32, height: f32) -> Collider {
    use crate::world::interior::WALL;
    let head = shell::door_head(class, height);
    let door = shell::door_width(class, width);
    let flank = (width - door) * 0.5;

    let mut plates: Vec<(Vec3, Quat, Collider)> = vec![
        (
            Vec3::new(0.0, (head + height) * 0.5, 0.0),
            Quat::IDENTITY,
            Collider::cuboid(width, height - head, depth),
        ),
        (
            Vec3::new(0.0, head * 0.5, -(depth - WALL) * 0.5),
            Quat::IDENTITY,
            Collider::cuboid(width, head, WALL),
        ),
    ];
    for side in [-1.0f32, 1.0] {
        plates.push((
            Vec3::new(side * (width - WALL) * 0.5, head * 0.5, 0.0),
            Quat::IDENTITY,
            Collider::cuboid(WALL, head, depth),
        ));
        plates.push((
            Vec3::new(
                side * (door + flank) * 0.5,
                head * 0.5,
                (depth - WALL) * 0.5,
            ),
            Quat::IDENTITY,
            Collider::cuboid(flank, head, WALL),
        ));
    }
    Collider::compound(plates)
}

#[cfg(test)]
mod tests {
    /// The plaque over a shop door and the balconies on the wall above it are
    /// two decisions, and they have to come off two slices of the seed.
    ///
    /// They came off one. A style with no balconies pins the shell variant to
    /// `shell::BARE`, which is the constant 2, and the plaque was the shell
    /// variant — so every supermarket in Landshüpf was the third name on the
    /// list, every restaurant the third restaurant, every hotel the third
    /// hotel, in a town with twelve, thirteen and eighteen of them to choose
    /// from. Nothing was out of place and nothing crashed; the city just only
    /// knew three shop names.
    #[test]
    fn a_town_with_no_balconies_still_knows_more_than_one_shop_name() {
        let seeds: Vec<u64> = (0..400)
            .map(|i| {
                let at = Vec2::new((i % 20) as f32 * 17.0, (i / 20) as f32 * 23.0);
                super::super::rooftop::seed_for(
                    0xA17E_5EED,
                    super::super::citygen::Rect::new(at, at + Vec2::splat(9.0)),
                )
            })
            .collect();
        // The old town wears the bare wall, which is exactly the case that
        // made the plaque a constant.
        assert!(!CityStyle::Landshuepf.balconies());
        for &seed in &seeds {
            assert_eq!(shell_variant(seed, CityStyle::Landshuepf), shell::BARE);
        }
        // And the plaque still reaches every name on the longest run there is.
        let longest = 18;
        let seen: std::collections::HashSet<u32> = seeds
            .iter()
            .map(|&seed| plaque_variant(seed) % longest)
            .collect();
        assert_eq!(
            seen.len(),
            longest as usize,
            "400 buildings hung only {} of {longest} plaques",
            seen.len()
        );
    }

    use super::*;

    /// A ball thrown flat at a wall, and how fast it comes back off it.
    ///
    /// No gravity and no ground: the only contact is the wall, so the speed
    /// it leaves with is the combined restitution and nothing else.
    fn rebound_off(wall: Option<Restitution>) -> f32 {
        use crate::bounce::testing::{TICK, finish, physics_app};
        let mut app = physics_app(TICK);
        app.insert_resource(Gravity(Vec3::ZERO));
        let mut slab = app.world_mut().spawn((
            RigidBody::Static,
            Collider::cuboid(1.0, 6.0, 6.0),
            Transform::from_xyz(3.0, 0.0, 0.0),
        ));
        if let Some(wall) = wall {
            slab.insert(wall);
        }
        let ball = app
            .world_mut()
            .spawn((
                RigidBody::Dynamic,
                Collider::sphere(0.3),
                Transform::default(),
                LinearVelocity(Vec3::X * 7.0),
            ))
            .id();
        finish(&mut app);
        for _ in 0..90 {
            app.update();
        }
        -app.world().get::<LinearVelocity>(ball).unwrap().x
    }

    #[test]
    fn a_building_wall_gives_nothing_back_and_the_rest_of_the_city_still_does() {
        // The control first: a wall with no opinion is rubber, at the city's
        // own restitution — which is what `world::rubber` changing `Max` to
        // `Average` must not have taken away.
        let restitution = crate::core::config::GameConfig::default()
            .bounce
            .restitution;
        let rubber = rebound_off(None);
        assert!(
            (rubber - 7.0 * restitution).abs() < 0.7,
            "a plain wall threw a 7 m/s ball back at {rubber:.2} m/s"
        );
        // And the masonry, which the `Min` rule has to actually win.
        let dead = rebound_off(Some(dead_wall()));
        assert!(
            dead.abs() < 0.3,
            "a building wall threw a 7 m/s ball back at {dead:.2} m/s"
        );
    }

    /// A ray through the middle of the doorway passes; the same ray a door's
    /// width to the side does not. Asked of the collider itself, because the
    /// shell's own test only vouches for the mesh.
    #[test]
    fn the_compound_collider_keeps_the_doorway_open() {
        let (width, depth, height) = (18.0, 16.0, 20.0);
        let class = FacadeClass::for_height(height);
        let collider = enterable_collider(class, width, depth, height);

        // Each ray starts a building-depth out front and stops at the middle
        // of the room — long enough to pierce the front wall, short enough
        // not to report the back wall as a bricked-up door.
        let waist = shell::door_head(class, height) * 0.5;
        let through = collider.intersects_ray(
            Vec3::ZERO,
            Quat::IDENTITY,
            Vec3::new(0.0, waist, depth),
            Vec3::NEG_Z,
            depth,
        );
        assert!(!through, "the doorway is bricked up");

        let beside = collider.intersects_ray(
            Vec3::ZERO,
            Quat::IDENTITY,
            Vec3::new(shell::door_width(class, width) * 1.5, waist, depth),
            Vec3::NEG_Z,
            depth,
        );
        assert!(beside, "the front wall beside the door is missing");

        // And over the head the building is sealed again.
        let above = collider.intersects_ray(
            Vec3::ZERO,
            Quat::IDENTITY,
            Vec3::new(0.0, shell::door_head(class, height) + 1.0, depth),
            Vec3::NEG_Z,
            depth,
        );
        assert!(above, "there is a hole over the door head");
    }

    #[test]
    fn the_cube_faces_all_agree_about_up() {
        let mesh = unit_cube_mesh();
        let positions = mesh.attribute(Mesh::ATTRIBUTE_POSITION).unwrap();
        let uvs = mesh.attribute(Mesh::ATTRIBUTE_UV_0).unwrap();
        let (positions, uvs) = match (positions, uvs) {
            (
                bevy::render::mesh::VertexAttributeValues::Float32x3(p),
                bevy::render::mesh::VertexAttributeValues::Float32x2(u),
            ) => (p, u),
            _ => panic!("unexpected attribute formats"),
        };

        // The four side faces come first. On every one of them, V must climb
        // with Y, or facades land sideways or upside down.
        for vertex in 0..16 {
            let y = positions[vertex][1];
            let v = uvs[vertex][1];
            assert_eq!(
                y > 0.0,
                v > 0.5,
                "side vertex {vertex} has V running against Y"
            );
        }
    }

    /// A roof's chippings are the same size on every roof.
    ///
    /// They were not: the tiling was a fixed six repeats over whatever size of
    /// unit cube the roof happened to be, so a four-metre outhouse got a
    /// repeat every seventy centimetres and a forty-metre block got one every
    /// seven metres. Seven metres of gravel photograph magnified is a smear
    /// with streaks in it, and a flat roof is the largest surface in any
    /// aerial. Held to within a factor of two of the true grain, which is as
    /// close as five buckets get over a ten-to-one range of roofs.
    #[test]
    fn a_roof_is_the_same_gravel_whatever_size_it_is() {
        for extent in [4.0f32, 7.0, 11.0, 18.0, 26.0, 40.0, 60.0] {
            let repeat = extent / ROOF_BUCKETS[roof_bucket(extent)];
            assert!(
                (ROOF_GRAIN * 0.5..=ROOF_GRAIN * 2.0).contains(&repeat),
                "a {extent}m roof repeats every {repeat:.2}m against a {ROOF_GRAIN}m grain"
            );
        }
    }

    #[test]
    fn ground_buckets_pick_the_nearest_tiling() {
        // A 20m block wants about 8 tiles across; a 60m block wants 23.
        assert_eq!(ground_bucket(20.0), 0);
        assert_eq!(ground_bucket(62.0), GROUND_BUCKETS.len() - 1);
        // Anything degenerate still has to land in range.
        for extent in [0.0, 0.5, 5.0, 400.0] {
            assert!(ground_bucket(extent) < GROUND_BUCKETS.len());
        }
    }

    #[test]
    fn every_district_palette_and_class_addresses_a_distinct_material() {
        let districts = [
            District::Downtown,
            District::Midtown,
            District::Residential,
            District::Industrial,
            District::Park,
        ];
        let mut seen = std::collections::HashSet::new();
        for district in districts {
            for palette in 0..PALETTE_SIZE {
                for class in FacadeClass::ALL {
                    let slot = district_index(district) * PALETTE_SIZE as usize + palette as usize;
                    assert!(
                        seen.insert(slot * CLASS_COUNT + class.index()),
                        "material index collision at {district:?}/{palette}/{class:?}"
                    );
                }
            }
        }
        // The quarters address their own groups past the districts' five,
        // colliding with nothing.
        for quarter in [Quarter::Italia, Quarter::Fernost] {
            for palette in 0..PALETTE_SIZE {
                for class in FacadeClass::ALL {
                    let slot = quarter_index(quarter) * PALETTE_SIZE as usize + palette as usize;
                    assert!(
                        seen.insert(slot * CLASS_COUNT + class.index()),
                        "material index collision at {quarter:?}/{palette}/{class:?}"
                    );
                }
            }
        }
        // And the plasters only a known house wears, past both.
        for plaster in PALETTE_SIZE..PALETTE_SIZE * 2 {
            for class in FacadeClass::ALL {
                let slot = paint_slot(District::Industrial, None, plaster);
                assert!(seen.insert(slot * CLASS_COUNT + class.index()));
            }
        }
        assert_eq!(
            seen.len(),
            (districts.len() + 3) * PALETTE_SIZE as usize * CLASS_COUNT
        );
        // And the shader's table has a row for every one of them.
        assert_eq!(seen.len(), super::super::facade::PAINT_SLOTS * CLASS_COUNT);
    }

    #[test]
    fn the_quarters_are_wedges_somewhere_in_the_middle_ring() {
        use super::super::citygen::{Quarter, quarter_for};
        // Sweep the ring on two seeds: both quarters must exist, must not
        // overlap, and must leave most of the city unthemed.
        for seed in [0xA17E_5EED_u64, 2709413613] {
            let mut italia = 0;
            let mut fernost = 0;
            let mut plain = 0;
            for i in 0..720 {
                let angle = i as f32 / 720.0 * std::f32::consts::TAU;
                let at = Vec2::new(angle.cos(), angle.sin()) * 470.0;
                match quarter_for(seed, at) {
                    Some(Quarter::Italia) => italia += 1,
                    Some(Quarter::Fernost) => fernost += 1,
                    None => plain += 1,
                }
            }
            assert!(italia > 0, "seed {seed:#x} has no Klein-Neapel");
            assert!(fernost > 0, "seed {seed:#x} has no Fernost-Viertel");
            assert!(
                plain > (italia + fernost) * 2,
                "seed {seed:#x} is more theme park than city"
            );
            // And the wedges stop at the rings: downtown and the far belt
            // stay themselves.
            assert!(quarter_for(seed, Vec2::new(50.0, 0.0)).is_none());
            assert!(quarter_for(seed, Vec2::new(900.0, 0.0)).is_none());
        }
    }
}
