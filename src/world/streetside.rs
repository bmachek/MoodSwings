//! Filling a real town: pavements laid along its streets, and buildings lined
//! up on them.
//!
//! `world::atlas` gives the game Landshut's road network and nothing else. A
//! network is not a city — without pavements the whole world is carriageway,
//! and without buildings there is nothing to walk between. This is what puts
//! them there.
//!
//! ## Why not blocks
//!
//! The generator works the other way round: it lays out rectangular blocks and
//! subdivides each into lots. That needs the *faces* of the street network —
//! the closed loops of road that enclose a block — and finding those in an
//! arbitrary planar graph is a half-edge traversal with every degenerate case
//! a real map contains: dead ends, dual carriageways, footpaths that cross
//! without a junction, ways that leave the square. It is a fortnight of work
//! and it is the wrong fortnight, because a town was never built that way.
//!
//! A town was built *along its streets*. Somebody bought a frontage and put a
//! house on it, and the block in the middle is whatever was left. So that is
//! what happens here: march down each side of each street, hand out frontages,
//! and let the middle be the middle. It needs no faces, no polygons and no
//! subdivision, and it produces the thing the faces were only ever a means to.
//!
//! ## What keeps two streets from building into each other
//!
//! Nothing in the marching does — two streets thirty metres apart will both
//! want the ground between them. So every building is checked against the ones
//! already placed, through a coarse spatial grid: a candidate whose middle is
//! nearer an existing middle than the two of them can both fit is dropped, and
//! the frontage carries on past the gap. The gaps are not a defect. A back
//! street that is built up on one side and open on the other is what the inside
//! of a real block looks like.

use bevy::platform::collections::HashMap;
use bevy::prelude::*;
use rand::RngExt;
use rand_chacha::ChaCha8Rng;

use super::buildings::{ChunkOf, SIDEWALK_HEIGHT};
use super::citygen::{
    Block, Building, BuildingKind, CityLayout, District, PALETTE_SIZE, Rect, SIDEWALK_WIDTH,
};
use super::roadgraph::RoadEdge;
use crate::core::config::CityStyle;

/// How far a pavement strip is drawn. The same as a building's far shell: a
/// kerb is what tells you where the road stops, and a street without one reads
/// as a runway from any distance.
pub const RANGE: f32 = 900.0;

/// Clear of a junction, so nothing is built across a crossing.
const JUNCTION_CLEAR: f32 = 9.0;

/// And clear of a plain bend, which is almost nothing.
///
/// The difference between these two is worth more than any other number in
/// this module. An edge here is one *segment* of a polyline, not a whole
/// street: a curved road arrives as a dozen edges of twenty-odd metres each,
/// and holding nine metres clear at both ends of every one of them leaves
/// three metres to build on and skips the rest outright. Landshut came out at
/// thirteen hundred buildings with the whole middle of every block bare.
///
/// A junction is a node three or more edges meet at. A node where exactly two
/// meet is a kink in one street, and a terrace runs straight through it.
const BEND_CLEAR: f32 = 0.6;

/// Frontage handed to one building, before the style's own lot scale.
const FRONTAGE: (f32, f32) = (9.0, 21.0);
/// And how far back it goes.
const DEPTH: (f32, f32) = (11.0, 19.0);

/// Chance the marcher leaves a hole rather than building the next frontage:
/// an entry to a yard, a gap somebody never filled, the corner of a block that
/// belongs to the street round the corner.
const HOLE: f32 = 0.26;
/// And how wide one is.
const HOLE_WIDTH: (f32, f32) = (5.0, 16.0);

/// How deep the ground a hole in the frontage puts on show runs before the
/// middle of the block takes over.
///
/// A little under the shallowest plot the marcher hands out, so a forecourt
/// laid across a gap never reaches past the back wall of the houses either
/// side of it. What is beyond that is the inside of the block, and that is the
/// ground shader's job — see `world::urban_mask`.
const FORECOURT: f32 = 9.5;

/// Anything narrower than this is a passage between two houses, not a yard,
/// and putting a gate across it would only draw attention to a hole three
/// metres wide.
const FORECOURT_MIN: f32 = 3.6;

/// A boundary's proportions: how tall a wall or a hedge across a gap stands,
/// and how thick it is.
///
/// Chest height at the top of the range. Higher and a street of gaps becomes a
/// street of walls, which is a different town from the one on the map; lower
/// and it stops hiding the ground it is there to hide.
const BOUNDARY_HEIGHT: (f32, f32) = (0.85, 1.45);
const BOUNDARY_THICK: f32 = 0.34;

/// How often a gap is left as a plain opening — a driveway, an entry, the way
/// through to somebody's yard.
///
/// A third, because that is roughly how often a hole in a real terrace is one.
/// Nought would fence the whole town off from itself, which is worse than the
/// bare meadow this replaced: at least meadow admits you can walk through it.
const OPENING: f32 = 0.32;

/// How far behind the building in front the back land starts, and how much
/// space is left between one outbuilding and the next.
const BACKYARD: (f32, f32) = (4.5, 13.0);

/// How many the marcher will try to put behind one frontage, and how often it
/// carries on to the next.
///
/// Three, falling off: a deep block gets a workshop and a garage behind the
/// house and then stops, which is what the back of a town looks like. Carrying
/// on further would build a second street with no street on it.
const OUTBUILDINGS: usize = 3;
const BACK_BUILT: f32 = 0.62;

/// An outbuilding's size against the frontage it stands behind, its own depth,
/// and how tall it is.
///
/// Small and low, and both matter. A back building the size of the house in
/// front of it is a second house, and a town of them reads as a housing estate
/// rather than as an old town with sheds behind it.
const BACK_SPAN: (f32, f32) = (0.45, 1.05);
const BACK_DEPTH: (f32, f32) = (4.0, 11.0);
const BACK_HEIGHT: (f32, f32) = (3.0, 7.5);

/// Cell of the occupancy grid, in metres. About the size of one building, so a
/// candidate only ever has to look at nine cells.
const CELL: f32 = 20.0;

/// How much of the sum of two buildings' circumradii has to separate their
/// middles before they are allowed to stand.
///
/// A circumradius is the circle a rectangle fits inside, so it overstates a
/// building's half-width by up to a factor of root two — which is why this is
/// well under one. At 0.80, which is where it started, two ordinary
/// fourteen-metre houses had to stand sixteen metres apart to be allowed:
/// a terrace was rejected as a clash, and the whole of Landshut came out at a
/// thousand buildings with holes everywhere. Below about 0.45 the check stops
/// rejecting real overlaps.
const CLEARANCE: f32 = 0.62;

// Nothing is built across a junction: the clearance at each end of a street has
// to be wide enough for the widest carriageway the baker emits — a fifteen-metre
// motorway — to cross without the corner building standing in it. And a street
// shorter than two clearances plus a frontage is skipped rather than half
// built, so that has to stay under the length of a back street.
const _: () = assert!(JUNCTION_CLEAR > 15.0 * 0.5);
const _: () = assert!(JUNCTION_CLEAR * 2.0 + FRONTAGE.0 < 30.0);

/// Where the town stops being a town, as a fraction of the half-extent.
///
/// A real extract has no districts in it — nobody tags a street "downtown" —
/// so the one thing the game can honestly read off the geometry is *where the
/// middle is*. Everything else is the road class: a shop belongs on a main
/// road and a house belongs on a back street, which is true of every town
/// anybody has ever walked through.
const CORE: f32 = 0.22;
const INNER: f32 = 0.55;

/// Meshes shared by every pavement in the town.
/// A stretch of street frontage the marcher handed to nobody.
///
/// The holes are not a defect — see the note at the top of this module about
/// what the inside of a real block looks like — but for as long as the marcher
/// recorded nothing, a hole meant the world plain ran straight up to the kerb,
/// which is the one thing a hole in a real town is never. It is a wall, a gate,
/// a yard entrance or a hardstanding. So the hole is now a thing rather than a
/// `continue`, and this is what it carries.
#[derive(Clone, Copy)]
pub struct Gap {
    /// Middle of the run, on the building line — the back edge of the pavement.
    centre: Vec2,
    /// The way a building here would have faced: local +Z back across the
    /// pavement, local +X along the street.
    yaw: f32,
    /// Away from the street, in the ground plane.
    outward: Vec2,
    /// How wide it runs along the street.
    span: f32,
    /// What stands on the boundary, if anything.
    boundary: Option<Boundary>,
    /// How tall that is.
    height: f32,
}

/// What somebody put across the gap.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Boundary {
    /// Rendered blockwork, the same grey the pavement is.
    Wall,
    /// Clipped, and the same leaves the parks are — see `world::vegetation`.
    Hedge,
}

/// Every gap in the town's frontage, filed by `EdgeId`.
///
/// A resource because it is decided in `generate_city` and spent in
/// `setup_ground`, which are two systems with a sync point between them; the
/// meshes it turns into live in [`Ribbons`] with everything else that is built
/// once and streamed many times.
#[derive(Resource, Default, Clone)]
pub struct Frontage {
    gaps: Vec<Vec<Gap>>,
}

impl Frontage {
    /// How many holes the marcher left, over the whole town. Log line and test
    /// hook; nothing in the game asks.
    pub fn len(&self) -> usize {
        self.gaps.iter().map(Vec::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.gaps.iter().all(Vec::is_empty)
    }
}

#[derive(Resource)]
pub struct StreetsideKit {
    /// One upright unit face: a metre wide, a metre tall, standing on `y = 0`
    /// and looking down its own local +Z.
    ///
    /// A kerb used to be a unit *cube* scaled to the length of its street, and
    /// a cube has square ends — which is exactly what could not be squared with
    /// a junction that is not square. It is two of these instead: the face the
    /// carriageway sees and the face the gardens see, each scaled to its own
    /// length, because a mitred pavement is longer along its back than along
    /// its kerb. Everything between them is under the walking surface and has
    /// never been seen from anywhere.
    ///
    /// Shared, and that is the point: four upright faces per street batch into
    /// one draw where four thousand bespoke prisms would not.
    face: Handle<Mesh>,
}

pub fn build_assets(meshes: &mut Assets<Mesh>) -> StreetsideKit {
    StreetsideKit {
        face: meshes.add(super::buildings::with_tangents(upright_face())),
    }
}

/// How much of the top of a kerb is chamfered off, in metres: how far back the
/// top edge is set from the face, and how far down the face the chamfer
/// starts.
///
/// A real kerbstone has a bullnose or a chamfer of twenty to forty millimetres
/// and every one of them in this town had a razor arris instead. It is the
/// object the camera is nearest to for the entire game — a pavement edge is a
/// metre from the eye when you walk down one — and an infinitely thin edge
/// does not catch light, it aliases: at any distance it reads as a line drawn
/// on the road rather than as a stone with a top and a side.
///
/// Fifty by fifty, which is at the generous end of real and is what survives
/// being seen from a car going past.
pub const BULLNOSE: f32 = 0.05;

/// The upright of a kerb, standing on the ground and facing local +Z, with the
/// top edge chamfered back away from whatever it faces.
///
/// `Rectangle` would very nearly do, but it is centred on its own middle, and a
/// kerb is placed by the ground it stands on rather than by its waist. Half a
/// kerb height of offset in every transform is the sort of thing that is right
/// until the first time somebody scales one.
///
/// The chamfer is in *metres* on the depth axis and a fraction on the height
/// one, which is not an inconsistency: the transform scales this by
/// `(run, SIDEWALK_HEIGHT, 1.0)`, so the depth axis is already at true size
/// and the height axis is not.
fn upright_face() -> Mesh {
    let drop = BULLNOSE / SIDEWALK_HEIGHT;
    Mesh::new(
        bevy::render::mesh::PrimitiveTopology::TriangleList,
        bevy::asset::RenderAssetUsages::default(),
    )
    .with_inserted_attribute(
        Mesh::ATTRIBUTE_POSITION,
        vec![
            // The face.
            [-0.5, 0.0, 0.0],
            [0.5, 0.0, 0.0],
            [0.5, 1.0 - drop, 0.0],
            [-0.5, 1.0 - drop, 0.0],
            // And the chamfer, running up and back to the top edge. Back is
            // local −Z, which is away from whatever the face looks at: for the
            // kerb that is away from the road, so the top edge lands under the
            // near edge of the footway rather than out over the gutter.
            [0.5, 1.0, -BULLNOSE],
            [-0.5, 1.0, -BULLNOSE],
        ],
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, {
        // The chamfer's own normal, at forty-five degrees between the face
        // and the sky. Its two vertices are separate from the face's, so
        // the arris stays an arris rather than being smoothed into a
        // sausage.
        let slope = Vec3::new(0.0, 1.0, 1.0).normalize().to_array();
        vec![
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 1.0],
            slope,
            slope,
        ]
    })
    .with_inserted_attribute(
        Mesh::ATTRIBUTE_UV_0,
        vec![
            [0.0, 1.0],
            [1.0, 1.0],
            [1.0, drop],
            [0.0, drop],
            [1.0, 0.0],
            [0.0, 0.0],
        ],
    )
    .with_inserted_indices(bevy::render::mesh::Indices::U32(vec![
        0, 1, 2, 0, 2, 3, 3, 2, 4, 3, 4, 5,
    ]))
}

/// One quad of carriageway per street, and one per junction.
///
/// A generated city needs none of this: its ground *is* the asphalt and its
/// block slabs carve the streets out of it as negative space, which is one quad
/// for the whole world. That trick only works when the blocks tile the ground,
/// and a real town's do not — so it runs the other way round here. The ground
/// is grass, and the roads are laid on top of it.
///
/// The meshes are built once, at startup, and never again. They cannot be
/// shared — a ribbon's UVs carry its own length and width so the asphalt tiles
/// at the right size however long the street is — and building them in the
/// streaming path would add two thousand meshes to `Assets<Mesh>` every time a
/// chunk came back, for ever.
#[derive(Resource)]
pub struct Ribbons {
    /// Indexed by `EdgeId`.
    roads: Vec<Handle<Mesh>>,
    /// The paving of each crossing, indexed by `NodeId` and cut to the arms
    /// that meet there — see [`plate`]. `None` at the nine nodes in ten that
    /// are a bend in one street rather than a junction between two.
    plates: Vec<Option<Handle<Mesh>>>,
    /// One material per [`super::atlas::Surface`], indexed by its own `index`.
    paving: [Handle<super::road::RoadMaterial>; 4],
    /// The zebra at each end of each street, indexed by `EdgeId`, carrying the
    /// crown of the road it is painted on. `None` on any street that gets no
    /// crossing — a cobbled one, or one too short to want one.
    ///
    /// A crossing has to be a mesh of its own rather than the shared quad every
    /// other marking uses, because it is the one marking that spans the *width*
    /// of a cambered road. A centre line does not: it sits on the crown, which
    /// is a single number.
    crossings: Vec<Option<Handle<Mesh>>>,
    /// The two pavements of each street, indexed by `EdgeId` then by side —
    /// 0 for the clockwise side of the run from `a` to `b`, 1 for the
    /// anticlockwise one. `None` where the street is too short to carry one
    /// once both its ends have been given back to the crossings.
    strips: Vec<[Option<Strip>; 2]>,
    slabs: Handle<StandardMaterial>,
    /// What fills the holes in the frontage, filed by `EdgeId`.
    ///
    /// One mesh each rather than one shared shape scaled to fit, for the reason
    /// the road ribbons are: a mesh carries its own size in its UVs, and a
    /// gravel yard sixteen metres wide drawn with a one-repeat quad is not
    /// gravel, it is a photograph of gravel stretched over a yard. The hedge
    /// version of that is worse — the repeat comes out eight times wider than
    /// it is tall, and through an alpha mask a hedge becomes a venetian blind.
    /// They are built at startup, in [`build_ribbons`], and never in the
    /// streaming path.
    courts: Vec<Vec<Court>>,
    court: Handle<StandardMaterial>,
    /// What a boundary is made of, built and planted.
    wall: Handle<StandardMaterial>,
    hedge: Handle<StandardMaterial>,
}

/// The meshes one hole in the frontage turns into.
struct Court {
    /// The forecourt quad, sized to the hole.
    ground: Handle<Mesh>,
    /// The box across the back of the pavement, sized and tiled for whichever
    /// kind of boundary it is. `None` where the gap is an opening.
    boundary: Option<Handle<Mesh>>,
    gap: Gap,
}

/// One pavement, as the two meshes it is drawn with and the box it is felt as.
///
/// The meshes are per street *and per side*, which they have to be: the two
/// pavements of one street are cut differently at both ends, because the
/// street they give way to is a different street on each side. A shared mesh
/// scaled to length — which is what the kerbs used to be — cannot express a
/// mitre, and the mitre is the whole of what was wrong.
#[derive(Clone)]
struct Strip {
    /// The walking surface, on a quad that carries its own size in its UVs and
    /// its own mitre at each end.
    ///
    /// Per street *and per side*, which it has to be: the two pavements of one
    /// street give way to a different street at each of their four ends, so no
    /// two of them are the same shape. It used to be one mesh per street,
    /// shared by both sides and squeezed along its length, which is why a
    /// mitre was not expressible.
    footway: Handle<Mesh>,
    /// The kerb face the carriageway sees: how far its middle sits along the
    /// street from the street's middle, and how long it is.
    kerb: (f32, f32),
    /// And the face the gardens see, which at a mitred corner is the longer of
    /// the two.
    back: (f32, f32),
    /// Where the collider goes, in the same terms.
    ///
    /// Deliberately the *conservative* box inside the mitred outline rather
    /// than the outline itself: a convex hull per pavement is nine thousand
    /// hulls, and what a box gives up is a wedge at an acute corner that
    /// nothing can reach without first driving over the kerb.
    body: (f32, f32),
}

impl Ribbons {
    /// The zebra for one street, already carrying that street's crown.
    pub fn crossing(&self, id: super::roadgraph::EdgeId) -> Option<&Handle<Mesh>> {
        self.crossings.get(id.0 as usize).and_then(|it| it.as_ref())
    }

    fn material(&self, surface: super::atlas::Surface) -> Handle<super::road::RoadMaterial> {
        self.paving[surface.index()].clone()
    }
}

/// Metres of road one repeat of the asphalt covers. The same number the one
/// big ground quad uses, so a ribbon and a generated city's road are the same
/// asphalt at the same size.
const TILE: f32 = super::ASPHALT_TILE;

/// Metres of pavement one repeat of the slabs covers.
///
/// The pavement wears `set::PAVEMENT`, which is a mosaic of about forty stones
/// across a square repeat. At 2.5 m a stone is 6 cm, which is what a German
/// Gehsteig is actually laid in; at the 1.45 m this used to be it was 3.5 cm
/// and the pavement read as sandpaper.
const FOOTWAY_TILE: f32 = 2.5;

/// A flat quad `width` by `length`, lying in XZ, with UVs that tile a paving
/// of size `tile` at its true size.
fn ribbon(width: f32, length: f32, tile: f32) -> Mesh {
    let (hw, hl) = (width * 0.5, length * 0.5);
    let (u, v) = (width / tile, length / tile);
    Mesh::new(
        bevy::render::mesh::PrimitiveTopology::TriangleList,
        bevy::asset::RenderAssetUsages::default(),
    )
    .with_inserted_attribute(
        Mesh::ATTRIBUTE_POSITION,
        vec![
            [-hw, 0.0, -hl],
            [hw, 0.0, -hl],
            [hw, 0.0, hl],
            [-hw, 0.0, hl],
        ],
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, 1.0, 0.0]; 4])
    .with_inserted_attribute(
        Mesh::ATTRIBUTE_UV_0,
        vec![[0.0, 0.0], [u, 0.0], [u, v], [0.0, v]],
    )
    // Wound anticlockwise seen from above, which is the way round that faces
    // *up*. The obvious order — 0,1,2 then 0,2,3 across those four corners —
    // is clockwise from above, so every ribbon in the city was back-facing and
    // culled: two thousand invisible roads, and a town that looked like it had
    // grass where its carriageways should be.
    .with_inserted_indices(bevy::render::mesh::Indices::U32(vec![0, 2, 1, 0, 3, 2]))
}

/// One zebra, carrying the crown of the road under it.
///
/// Full size rather than a unit quad scaled to fit: the whole point is the
/// curve across it, and a curve does not survive being scaled by a transform
/// that knows nothing about it.
fn crossing_quad(width: f32, depth: f32, level: f32) -> Mesh {
    let (hw, hl) = (width * 0.46, depth * 0.5);
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    for row in 0..2 {
        let z = if row == 0 { -hl } else { hl };
        for column in 0..CROWN_COLUMNS {
            let u = column as f32 / (CROWN_COLUMNS - 1) as f32;
            let x = -hw + u * hw * 2.0;
            positions.push([x, super::road::crown(width, x) * level, z]);
            let slope = super::road::crown_slope(width, x) * level;
            normals.push(Vec3::new(-slope, 1.0, 0.0).normalize().to_array());
            uvs.push([u, row as f32]);
        }
    }
    let mut indices = Vec::new();
    for column in 0..CROWN_COLUMNS - 1 {
        let here = column as u32;
        let across = CROWN_COLUMNS as u32;
        indices.extend([here, here + across, here + 1]);
        indices.extend([here + 1, here + across, here + across + 1]);
    }
    Mesh::new(
        bevy::render::mesh::PrimitiveTopology::TriangleList,
        bevy::asset::RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, normals)
    .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uvs)
    .with_inserted_indices(bevy::render::mesh::Indices::U32(indices))
}

/// How finely a cambered carriageway is cut across its width and along its
/// length.
///
/// Seven columns rather than two, because the crown is a parabola and two
/// columns make it a flat plane; and a row every four metres, because the
/// crown fades into a junction over nine and a fade drawn in one step is a
/// crease. That is 7 x N vertices for a street instead of 4 — about sixty for
/// the median Landshut segment, against the two thousand a building costs.
const CROWN_COLUMNS: usize = 7;
const CROWN_ROW: f32 = 4.0;

/// A carriageway with a crown on it.
///
/// The same quad as [`ribbon`] with its middle lifted. Two things about how it
/// is lifted matter more than the shape.
///
/// It is built *upward* from the road bed and never below it. The ground under
/// this town is one plane at exactly zero with the bed fourteen millimetres
/// over it, so a gutter cut below the bed is eaten by the ground and comes out
/// as a stripe of back-land grit down every kerb. The gutters stay where the
/// road was and the middle goes up.
///
/// And the lift stops at the kerb line rather than at the mesh's edge. A
/// carriageway ribbon runs [`KERB_UNDERLAP`] past its own width on each side so
/// the asphalt goes *under* the kerb; that overhang has to stay flat, because
/// it is what the kerb slab sits on.
fn cambered(
    width: f32,
    underlap: f32,
    length: f32,
    reach: f32,
    tile: f32,
    flat: (bool, bool),
) -> Mesh {
    let (hw, hl) = (width * 0.5 + underlap, reach * 0.5);
    let rows = ((reach / CROWN_ROW).ceil() as usize).max(2);
    let mut positions = Vec::with_capacity(CROWN_COLUMNS * (rows + 1));
    let mut normals = Vec::with_capacity(positions.capacity());
    let mut uvs = Vec::with_capacity(positions.capacity());

    for row in 0..=rows {
        let t = row as f32 / rows as f32;
        let z = -hl + t * reach;
        // Where this row is along the *street*, which is shorter than the
        // ribbon: a ribbon overhangs both its nodes by half its own width so
        // consecutive ones overlap at a bend.
        let along = z + length * 0.5;
        let (level, rate) = super::road::crown_fade(along.clamp(0.0, length), length, flat);
        for column in 0..CROWN_COLUMNS {
            let u = column as f32 / (CROWN_COLUMNS - 1) as f32;
            let x = -hw + u * hw * 2.0;
            let lift = super::road::crown(width, x);
            positions.push([x, lift * level, z]);
            // The surface of y = f(x, z) has normal (-df/dx, 1, -df/dz).
            let slope = super::road::crown_slope(width, x) * level;
            let run = lift * rate;
            normals.push(Vec3::new(-slope, 1.0, -run).normalize().to_array());
            uvs.push([(x + hw) / tile, (z + hl) / tile]);
        }
    }

    let mut indices = Vec::with_capacity(rows * (CROWN_COLUMNS - 1) * 6);
    for row in 0..rows {
        for column in 0..CROWN_COLUMNS - 1 {
            let here = (row * CROWN_COLUMNS + column) as u32;
            let across = CROWN_COLUMNS as u32;
            // Wound the same way round as `ribbon`, which is the way round that
            // faces up — see the note there, and the two thousand invisible
            // roads that established it.
            indices.extend([here, here + across, here + 1]);
            indices.extend([here + 1, here + across, here + across + 1]);
        }
    }

    Mesh::new(
        bevy::render::mesh::PrimitiveTopology::TriangleList,
        bevy::asset::RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, normals)
    .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uvs)
    .with_inserted_indices(bevy::render::mesh::Indices::U32(indices))
}

/// How shallow a crossing has to be before the mitre stops being believed.
///
/// Two kerb lines meeting at nothing intersect a hundred metres away, and the
/// pavement that would honour it is a spike down the middle of a street. Under
/// this the two are treated as one line: they butt at the node and whatever
/// width they do not share shows as a jog in the kerb, which is what a real
/// kerb does where a street widens.
const NEARLY_STRAIGHT: f32 = 0.035;

/// How far a mitre may run *past* its own node, against the two half-widths.
///
/// Only the negative side is bounded, and only because of one shape: a street
/// that doubles back on itself. Two arms ten degrees apart have outer kerbs
/// that are nearly parallel and meet a long way behind the node, so honouring
/// the mitre would run the pavement sixty metres up the other side of the
/// hairpin. A right-angled bend — the sharpest turn a street really makes —
/// wants half of this, so nothing that is a corner is affected.
///
/// The positive side is deliberately *not* capped. A fork at twenty degrees
/// genuinely does want a thirty-metre wedge of pavement, because that is what
/// the tip of the block between two diverging streets is, and capping it was
/// putting the pavement back in the road at exactly the corners this was
/// written to fix. Where the wedge will not fit, [`strips`] drops the pavement
/// rather than laying a short one across the crossing.
const MITRE_REACH: f32 = 1.0;

/// Where one arm's kerb line crosses the kerb line of the arm beside it,
/// measured along this arm from the node they share.
///
/// This is the whole of what was wrong with the pavements of a town read off a
/// map, so it is worth being precise about. Take two streets leaving a node,
/// `mine` and `theirs` half a carriageway wide each, with `gap` the angle
/// swept from one to the other on the side the pavement is on. Their kerb
/// lines — each parallel to its own street, each offset by its own half-width
/// — cross at
///
/// ```text
///     t = (theirs + mine · cos gap) / sin gap
/// ```
///
/// along mine. At a right angle that is `theirs`, which is the answer the old
/// code had: stop where the crossing carriageway starts. Everywhere else it is
/// not. At forty degrees it is nearly twice as far, and the difference is the
/// slab of pavement that used to be left lying in the road. Past a right angle
/// it goes *negative*, and that is right too: the outside of a bend has to run
/// past the node, or the corner shows a notch.
///
/// The same formula with both offsets pushed out by a pavement's width gives
/// where the *backs* of the two pavements cross. The segment between the two
/// crossings is the joint, and cutting both pavements along it is what makes
/// the band turn the corner without either half straying into the other's
/// street. Everything else here follows from that one line.
pub fn mitre(mine: f32, theirs: f32, gap: f32) -> f32 {
    let (sin, cos) = gap.sin_cos();
    if sin.abs() < NEARLY_STRAIGHT {
        // Straight on, or laid along itself. Butting at the node is right for
        // the first — a street that widens shows the change as a jog in the
        // kerb, which is what a real kerb does. The second is two ways of the
        // extract on top of each other, and the only honest answer is a number
        // no street is long enough to satisfy, so no pavement is laid at all.
        return if cos > 0.0 { UNBUILDABLE } else { 0.0 };
    }
    ((theirs + mine * cos) / sin).max(-(mine + theirs) * MITRE_REACH)
}

/// A mitre no street can honour. Whatever asks for it goes unpaved.
const UNBUILDABLE: f32 = 1.0e6;

/// The shortest run of pavement worth laying, in metres.
const SHORTEST_PAVEMENT: f32 = 0.6;

/// Two cuts taken from opposite ends of one street that together want more of
/// it than there is.
///
/// This is what used to delete the pavement, and it deleted a lot of it: 361
/// of Landshut's 4574 pavement sides, 2.7 km of kerb, including 36 m of the
/// Altstadt and a 51 m run of Podewilsstraße — and 57% of the town's real
/// junctions had at least one arm arriving with no pavement on it. A hole in a
/// pavement is the one thing the module's own doc says a town never has.
///
/// The old rule was all-or-nothing because the two cuts were believed
/// absolutely. They should not be: a mitre says where two kerb lines *would*
/// cross, and on a short block between two wide junctions they cross past the
/// far end of the street. What is actually there is not nothing. It is a
/// pavement that both ends have eaten into, and the honest answer is to let
/// each end keep its share of what there is.
///
/// So: only the parts of the two cuts that reach *into* the street compete —
/// a negative cut runs out past its own node and costs the other end nothing —
/// and when the two together overrun, both are scaled down by the same factor.
/// Each end still gives way in proportion to how much it asked for, which is
/// what keeps a wide arterial taking more of the corner than the lane beside
/// it, and the pavement stops short of both crossings instead of vanishing.
///
/// `keep` is what must be left over. On the kerb line that is a real minimum;
/// on the back line it is zero, because a back line collapsing to a point is
/// not a failure — it is a wedge, which is exactly what a pavement is on a
/// short block between two junctions.
fn share(a: f32, b: f32, length: f32, keep: f32) -> (f32, f32) {
    let (into_a, into_b) = (a.max(0.0), b.max(0.0));
    // Whatever the two cuts spend outside the street is not the street's to
    // give, so it comes off the length before the two are asked to share it.
    let room = length - keep - (a - into_a) - (b - into_b);
    if into_a + into_b <= room || into_a + into_b <= 0.0 {
        return (a, b);
    }
    let scale = room.max(0.0) / (into_a + into_b);
    (a - into_a + into_a * scale, b - into_b + into_b * scale)
}

/// One street leaving a junction: which way, how wide, and which edge it is.
struct Arm {
    bearing: f32,
    half: f32,
    edge: super::roadgraph::EdgeId,
}

/// The arms of every junction, sorted anticlockwise.
///
/// Built once. Every street asks both of its nodes about both of its sides, so
/// sorting where it is needed would sort every junction four times over.
fn fans(layout: &CityLayout) -> Vec<Vec<Arm>> {
    let graph = &layout.graph;
    graph
        .nodes()
        .map(|(id, node)| {
            let mut arms: Vec<Arm> = node
                .edges
                .iter()
                .filter_map(|&edge| {
                    let e = graph.edge(edge);
                    let far = if e.a == id { e.b } else { e.a };
                    let out = graph.node(far).pos - node.pos;
                    Dir2::new(out).ok().map(|d| Arm {
                        bearing: d.y.atan2(d.x),
                        half: e.width * 0.5,
                        edge,
                    })
                })
                .collect();
            arms.sort_by(|a, b| a.bearing.total_cmp(&b.bearing));
            arms
        })
        .collect()
}

/// How far along an arm, from its node, one of its pavements starts.
///
/// Returns the cut on the kerb line and the cut on the back of the pavement:
/// the two ends of the joint this pavement is mitred against. `left` picks the
/// side — anticlockwise of the direction the arm leaves the node, which is the
/// side its own `+normal` is on.
fn joint(fan: &[Arm], edge: super::roadgraph::EdgeId, left: bool) -> (f32, f32) {
    let Some(index) = fan.iter().position(|arm| arm.edge == edge) else {
        return (0.0, 0.0);
    };
    let mine = fan[index].half;
    if fan.len() < 2 {
        // A dead end has no neighbour to give way to. The pavement runs to the
        // node and stops square, which is the one place in the town a square
        // end is the right answer.
        return (0.0, 0.0);
    }
    let count = fan.len();
    let (other, gap) = if left {
        let next = &fan[(index + 1) % count];
        (next.half, wrap(next.bearing - fan[index].bearing))
    } else {
        let previous = &fan[(index + count - 1) % count];
        (previous.half, wrap(fan[index].bearing - previous.bearing))
    };
    (
        mitre(mine, other, gap),
        mitre(mine + SIDEWALK_WIDTH, other + SIDEWALK_WIDTH, gap),
    )
}

/// An angle brought into the turn anticlockwise from one arm to the next.
fn wrap(angle: f32) -> f32 {
    let turn = angle % std::f32::consts::TAU;
    if turn <= 0.0 {
        turn + std::f32::consts::TAU
    } else {
        turn
    }
}

/// The paving of one crossing, cut to the arms that actually meet there.
///
/// This used to be a square, sized off the outer mitres and centred on the
/// node, laid *under* the arms' own ribbons to fill the diamond between them.
/// Every part of that sentence turned out to be wrong, and the way it was
/// wrong is the whole of the cobblestone fault:
///
///  - **Square.** A square is axis-aligned and a real town's streets are not,
///    so its corners stood out past the pavement into the front gardens — a
///    median of three metres and, at the worst node in Landshut, twenty-four.
///  - **Sized off the mitres.** A mitre is `1/sin` of the crossing angle, so a
///    shallow fork asked for a fifty-metre square, and the cap that stopped
///    that still allowed twenty-five. Worse, a *bend* — two arms nearly in
///    line — has no crossing angle at all, so the mitre came back unbuildable
///    and every bend took the cap.
///  - **At every node.** Nine nodes in ten here are not junctions at all; they
///    are the polyline vertices of a curved OSM way, spaced about ten metres
///    apart. So the squares overlapped into one continuous band of paving
///    running the length of every curved street, three metres wider than the
///    street on each side, exactly coplanar with each other, and painted with
///    the *surface of the widest arm*. On the Altstadt that is Kopfsteinpflaster,
///    which is how the Altstadt came to be a tarmac street with cobbles
///    spilled along the pavement beside it.
///
/// So: no plate at a bend, because the two ribbons already overlap by a
/// half-width there and there is nothing to fill; and where three or more
/// streets do meet, the plate is the convex hull of the arms' mouths — each
/// mouth being the width of its own carriageway, set back to where the two
/// kerb lines beside it cross. At a square crossing that is the crossing
/// square exactly; at a T it is the rectangle the through street makes with
/// the arm; at a fork it is the wedge between them. Nothing of it lies outside
/// the union of the corridors that meet there, which is the property the
/// square never had.
///
/// Returns `None` where there is nothing to pave.
fn plate(fan: &[Arm], at: Vec2) -> Option<Mesh> {
    if fan.len() < 3 {
        return None;
    }
    let mut mouth = Vec::with_capacity(fan.len() * 2);
    for index in 0..fan.len() {
        let mine = &fan[index];
        let previous = &fan[(index + fan.len() - 1) % fan.len()];
        let next = &fan[(index + 1) % fan.len()];
        // How far back this arm's mouth is: the further of the two kerb
        // crossings beside it, so the plate reaches whichever corner is
        // deepest. Never behind the node — with three arms there is always a
        // corner in front, and a mouth pulled backwards would only shrink the
        // hull.
        let reach = |other: &Arm, gap: f32| {
            let cap = (mine.half + other.half) * PLATE_REACH;
            mitre(mine.half, other.half, gap).clamp(0.0, cap)
        };
        let along = reach(next, wrap(next.bearing - mine.bearing))
            .max(reach(previous, wrap(mine.bearing - previous.bearing)));
        let direction = Vec2::from_angle(mine.bearing);
        let across = Vec2::new(-direction.y, direction.x) * mine.half;
        mouth.push(direction * along + across);
        mouth.push(direction * along - across);
    }
    let outline = hull(&mouth);
    if outline.len() < 3 {
        return None;
    }
    Some(super::buildings::with_tangents(fan_plan(&outline, at)))
}

/// How far along its own arm a junction plate's mouth may be set back, against
/// the two half-widths that decide it.
///
/// The mitre it is capping is unbounded as the crossing angle goes to nothing.
/// Two streets forking at fifteen degrees genuinely do have kerb lines that
/// cross forty metres away, and the paving between them genuinely is a long
/// wedge — but the pavement is mitred out even further than the plate is, so
/// what the cap gives up is covered by the pavement rather than left bare.
const PLATE_REACH: f32 = 2.0;

/// The convex hull of a handful of points, anticlockwise: Andrew's monotone
/// chain.
///
/// A hull rather than the outline in bearing order, because the outline in
/// bearing order is not always a simple polygon — a T-junction's through
/// street has two arms in line, whose kerb lines never cross, and the corner
/// between them is not a point but the whole width of the crossing.
fn hull(points: &[Vec2]) -> Vec<Vec2> {
    let mut sorted = points.to_vec();
    sorted.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    sorted.dedup_by(|a, b| a.distance_squared(*b) < 1.0e-6);
    if sorted.len() < 3 {
        return sorted;
    }
    let cross = |o: Vec2, a: Vec2, b: Vec2| (a - o).perp_dot(b - o);
    let mut chain: Vec<Vec2> = Vec::with_capacity(sorted.len() * 2);
    for pass in 0..2 {
        let start = chain.len();
        let walk: Box<dyn Iterator<Item = &Vec2>> = if pass == 0 {
            Box::new(sorted.iter())
        } else {
            Box::new(sorted.iter().rev())
        };
        for &point in walk {
            while chain.len() >= start + 2
                && cross(chain[chain.len() - 2], chain[chain.len() - 1], point) <= 0.0
            {
                chain.pop();
            }
            chain.push(point);
        }
        chain.pop();
    }
    chain
}

/// A convex outline lying in XZ, as a fan of triangles from its own middle.
///
/// The UVs are the *world* position divided by the tiling, not the position
/// within the plate: a junction and the streets running into it are then the
/// same continuous paving rather than two patterns meeting at a seam.
fn fan_plan(outline: &[Vec2], at: Vec2) -> Mesh {
    let middle = outline.iter().copied().sum::<Vec2>() / outline.len() as f32;
    let mut positions = Vec::with_capacity(outline.len() + 1);
    let mut uvs = Vec::with_capacity(positions.capacity());
    for point in std::iter::once(middle).chain(outline.iter().copied()) {
        positions.push([point.x, 0.0, point.y]);
        let uv = (at + point) / TILE;
        uvs.push([uv.x, uv.y]);
    }
    let mut indices = Vec::with_capacity(outline.len() * 3);
    for index in 0..outline.len() {
        let (a, b) = (1 + index as u32, 1 + ((index + 1) % outline.len()) as u32);
        // Wound so the face is up. Which way round that is depends on the
        // handedness of XZ, so it is measured rather than assumed — the same
        // argument `plan` makes, for the same reason: a quad wound the wrong
        // way is not dark, it is simply not there.
        let (p, q) = (outline[index], outline[(index + 1) % outline.len()]);
        if (p - middle).perp_dot(q - middle) < 0.0 {
            indices.extend([0, a, b]);
        } else {
            indices.extend([0, b, a]);
        }
    }
    Mesh::new(
        bevy::render::mesh::PrimitiveTopology::TriangleList,
        bevy::asset::RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, 1.0, 0.0]; uvs.len()])
    .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uvs)
    .with_inserted_indices(bevy::render::mesh::Indices::U32(indices))
}

/// The two pavements of one street, cut to the joints at both of its ends.
///
/// `None` where what is left after both crossings have been given their room
/// is not a pavement any more. A street with no pavement is a street with no
/// pavement; a street with a pavement lying across the crossing at the end of
/// it is what this whole module exists to stop.
fn strips(
    layout: &CityLayout,
    fans: &[Vec<Arm>],
    roads: &HashMap<(i32, i32), Vec<(super::roadgraph::EdgeId, Oblong)>>,
    edge_id: super::roadgraph::EdgeId,
    meshes: &mut Assets<Mesh>,
) -> [Option<Strip>; 2] {
    let graph = &layout.graph;
    let edge = graph.edge(edge_id);
    let length = edge.length;
    let half = edge.width * 0.5;
    // The street in world terms, which the corridor test below needs and the
    // mesh does not: the quad is built about the street's own middle.
    let (from, to) = (graph.node(edge.a).pos, graph.node(edge.b).pos);
    let middle = (from + to) * 0.5;
    let Ok(direction) = Dir2::new(to - from) else {
        return [None, None];
    };
    let normal = Vec2::new(-direction.y, direction.x);

    // At `a` the street leaves along `a -> b`, so the pavement on the world
    // `+normal` side is the anticlockwise one. At `b` it leaves the other way,
    // and the same pavement is on the *clockwise* side of that. Getting this
    // round the wrong way mitres every pavement against the street on the far
    // side of the road, which looks very nearly right and is wrong at every
    // junction that is not symmetrical.
    // A Gasse has no kerb to lay a pavement against. See [`flush`].
    if flush(edge) {
        return [None, None];
    }
    let mut out = [None, None];
    for (index, side) in [(0usize, -1.0f32), (1, 1.0)] {
        let left = side > 0.0;
        let (a_kerb, a_back) = joint(&fans[edge.a.0 as usize], edge_id, left);
        let (b_kerb, b_back) = joint(&fans[edge.b.0 as usize], edge_id, !left);
        // A mitre either end cannot honour is not a mitre, it is two ways of
        // the extract lying on top of each other. Those stay unpaved.
        if [a_kerb, b_kerb, a_back, b_back]
            .iter()
            .any(|cut| *cut >= UNBUILDABLE * 0.5)
        {
            continue;
        }
        // Where the two ends want more street than there is, they share it —
        // see [`share`]. The back line is allowed all the way down to a point,
        // because a pavement that has collapsed to a wedge is still a
        // pavement, and 186 of this town's sides are exactly that.
        let (a_kerb, b_kerb) = share(a_kerb, b_kerb, length, SHORTEST_PAVEMENT);
        let (a_back, b_back) = share(a_back, b_back, length, 0.0);

        let kerb_run = length - a_kerb - b_kerb;
        let back_run = (length - a_back - b_back).max(0.0);
        if kerb_run < SHORTEST_PAVEMENT {
            continue;
        }

        // The walking surface starts at the *back* of the kerb's chamfer, not
        // at the kerb line: laid to the kerb line it covers the chamfer, and a
        // chamfer nobody can see is four triangles.
        let across = side * (half + BULLNOSE);
        let back_across = side * (half + SIDEWALK_WIDTH);
        // The four corners, as (across, along) from the middle of the street.
        let corners = [
            Vec2::new(across, a_kerb - length * 0.5),
            Vec2::new(across, length * 0.5 - b_kerb),
            Vec2::new(back_across, length * 0.5 - b_back),
            Vec2::new(back_across, a_back - length * 0.5),
        ];
        // UVs run across the pavement and along the street, in true metres, so
        // a slab is a slab whatever the street does.
        let uvs = [
            Vec2::new(BULLNOSE, a_kerb),
            Vec2::new(BULLNOSE, length - b_kerb),
            Vec2::new(SIDEWALK_WIDTH, length - b_back),
            Vec2::new(SIDEWALK_WIDTH, a_back),
        ]
        .map(|uv| uv / FOOTWAY_TILE);

        // What a car may not drive through: the box that fits inside the
        // mitred outline, and never past either node, so two pavements meeting
        // at a corner cannot overlap. Overlapping static boxes are what took a
        // settled frame to three hundred milliseconds once already.
        let body_a = a_kerb.max(a_back).max(0.0) + KERB_BODY_INSET;
        let body_b = b_kerb.max(b_back).max(0.0) + KERB_BODY_INSET;
        let body_run = length - body_a - body_b;

        // Is this pavement lying in another street?
        //
        // A town read off a map has streets mapped as several parallel ways:
        // "Altstadt" is twenty-two of them, 1908 m of centreline for a street
        // that is seven hundred metres long and thirty wide, because the
        // carriageway, the parking lanes and the pedestrian half are each
        // their own way. Every one of them was being given two pavements, and
        // the ones facing inward landed on top of the next carriageway along.
        // What that draws is the market square as nine parallel stripes of
        // alternating paving.
        //
        // The same test a building takes, for the same reason, and it is
        // general rather than a special case for the Altstadt: wherever a
        // pavement would be laid in a road, there is no pavement there.
        let footway = Oblong {
            centre: middle
                + *direction * ((a_kerb - b_kerb) * 0.5)
                + normal * (side * (half + (BULLNOSE + SIDEWALK_WIDTH) * 0.5)),
            axis: *direction,
            half: Vec2::new(kerb_run, SIDEWALK_WIDTH - BULLNOSE) * 0.5,
        };
        if on_another_carriageway(roads, &footway, edge_id) {
            continue;
        }

        out[index] = Some(Strip {
            footway: meshes.add(super::buildings::with_tangents(plan(&corners, &uvs))),
            kerb: ((a_kerb - b_kerb) * 0.5, kerb_run),
            back: ((a_back - b_back) * 0.5, back_run),
            body: ((body_a - body_b) * 0.5, body_run.max(0.0)),
        });
    }
    out
}

/// How far short of the mitre the collider stops, at each end.
///
/// Butting two static boxes exactly is still a contact pair every tick. A hand's
/// width of daylight is not something anybody walks through and is the whole of
/// what stops the solver having an opinion about it.
const KERB_BODY_INSET: f32 = 0.25;

/// A flat convex polygon lying in XZ, given as `(across, along)` corners.
///
/// Wound from whatever order the corners arrive in rather than trusting it: a
/// mitred pavement can be cut either way round depending on which side of the
/// street it is, and a quad wound the wrong way is not dark or striped — it is
/// simply not there, with the ground showing through where the pavement was.
fn plan(corners: &[Vec2; 4], uvs: &[Vec2; 4]) -> Mesh {
    let positions: Vec<[f32; 3]> = corners.iter().map(|c| [c.x, 0.0, c.y]).collect();
    // Twice the signed area. Positive means the corners run one way round;
    // which way that is depends on the handedness of XZ, so it is measured
    // rather than assumed.
    let area: f32 = (0..4)
        .map(|i| {
            let (p, q) = (corners[i], corners[(i + 1) % 4]);
            p.x * q.y - q.x * p.y
        })
        .sum();
    let indices = if area < 0.0 {
        vec![0, 1, 2, 0, 2, 3]
    } else {
        vec![0, 2, 1, 0, 3, 2]
    };
    Mesh::new(
        bevy::render::mesh::PrimitiveTopology::TriangleList,
        bevy::asset::RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, 1.0, 0.0]; 4])
    .with_inserted_attribute(
        Mesh::ATTRIBUTE_UV_0,
        uvs.iter().map(|uv| [uv.x, uv.y]).collect::<Vec<_>>(),
    )
    .with_inserted_indices(bevy::render::mesh::Indices::U32(indices))
}

/// Builds the carriageway of a whole town, once.
#[allow(clippy::too_many_arguments)]
pub fn build_ribbons(
    layout: &CityLayout,
    frontage: &Frontage,
    meshes: &mut Assets<Mesh>,
    paving: [Handle<super::road::RoadMaterial>; 4],
    slabs: Handle<StandardMaterial>,
    court: Handle<StandardMaterial>,
    wall: Handle<StandardMaterial>,
    hedge: Handle<StandardMaterial>,
) -> Ribbons {
    let fans = fans(layout);
    // Every carriageway in the town, filed by cell, so a pavement can ask
    // whether the ground it wants is already a road — see the pavement's own
    // use of it in [`strips`].
    let corridors = corridors(layout);
    // The paving of each crossing, cut to it — see [`plate`], which is where
    // the square this replaced is argued with at length.
    let plates = layout
        .graph
        .nodes()
        .map(|(id, node)| plate(&fans[id.0 as usize], node.pos).map(|mesh| meshes.add(mesh)))
        .collect();
    let strips: Vec<_> = (0..layout.graph.edge_count())
        .map(|i| {
            strips(
                layout,
                &fans,
                &corridors,
                super::roadgraph::EdgeId(i as u32),
                meshes,
            )
        })
        .collect();
    let laid = strips
        .iter()
        .flatten()
        .filter(|side| side.is_some())
        .count();
    info!(
        "{laid} of {} pavement sides laid",
        layout.graph.edge_count() * 2
    );
    let roads = layout
        .graph
        .edges()
        .map(|edge| {
            // A hand's breadth wider than the carriageway, and longer than the
            // street by its own width.
            //
            // The length is so that ribbons overlap at every bend; without it a
            // kink in a street shows a green wedge on the outside of it. The
            // width is so the asphalt runs *under* the kerb, which is where a
            // road bed actually goes: any daylight between the two — from a
            // width that rounds differently, from two streets a metre out of
            // parallel — comes out as more road instead of as a green stripe
            // down the gutter.
            //
            // It used to be a whole pavement wider on each side, on the
            // argument that the pavement slab is an opaque box sitting over it
            // so none of the extra is ever seen. That argument holds only while
            // there *is* a pavement, and `strips` drops one on twelve edges in
            // a hundred — nineteen in a hundred of the cobbled ones. What was
            // seen there was three and a bit metres of carriageway lying at
            // road level exactly where the pavement should have been, in
            // whatever the street is paved with: on the Altstadt, a cobbled
            // strip along the kerb.
            // Flat into a real junction and straight through a bend: a
            // street that merely turns keeps its crown, and six nodes in seven
            // of a town read off a map are turns.
            let flat = (
                layout.graph.node(edge.a).edges.len() >= 3,
                layout.graph.node(edge.b).edges.len() >= 3,
            );
            // A flush lane has no pavement to hide the extra under, and
            // wants it anyway: it is paved wall to wall, so the ribbon is the
            // whole corridor rather than the carriageway inside it. Without
            // this the lane comes out as a four-metre ribbon with three metres
            // of open ground down each side of it — the same green stripe the
            // underlap above exists to prevent, just wider.
            let paved = if flush(edge) {
                edge.width + 2.0 * SIDEWALK_WIDTH
            } else {
                edge.width
            };
            meshes.add(super::buildings::with_tangents(cambered(
                paved,
                KERB_UNDERLAP,
                edge.length,
                edge.length + paved,
                TILE,
                flat,
            )))
        })
        .collect();
    // One quad per hole, sized to the hole. Landshut leaves about three
    // thousand of them, which is the same order as the pavement strips this
    // function already builds and a twentieth of what a chunk spawns.
    let courts = (0..layout.graph.edge_count())
        .map(|i| {
            frontage
                .gaps
                .get(i)
                .map(|gaps| {
                    gaps.iter()
                        .map(|gap| Court {
                            ground: meshes.add(super::buildings::with_tangents(ribbon(
                                gap.span, FORECOURT, GRIT_TILE,
                            ))),
                            boundary: gap.boundary.map(|kind| {
                                meshes.add(boundary_box(
                                    Vec3::new(gap.span, gap.height, BOUNDARY_THICK),
                                    match kind {
                                        // Blockwork somebody rendered
                                        // themselves, and a hedge's own clumps,
                                        // are not the same size and never look
                                        // right at the same repeat.
                                        Boundary::Wall => 1.2,
                                        Boundary::Hedge => 0.45,
                                    },
                                ))
                            }),
                            gap: *gap,
                        })
                        .collect()
                })
                .unwrap_or_default()
        })
        .collect();
    // The zebras, on the same crown their road carries. Built here rather than
    // in `markings` for the reason every other per-edge mesh is: a mesh knows
    // its own size, and there is exactly one of these per street.
    let crossings = layout
        .graph
        .edges()
        .map(|edge| {
            if edge.surface != super::atlas::Surface::Asphalt
                || edge.length < super::markings::MIN_CROSSING_LENGTH
            {
                return None;
            }
            let flat = (
                layout.graph.node(edge.a).edges.len() >= 3,
                layout.graph.node(edge.b).edges.len() >= 3,
            );
            let setback = edge.width * super::markings::CROSSING_SETBACK;
            // Both ends share one mesh, at whichever of them has flattened
            // further. They differ only where one end is a junction and the
            // other a bend, and the error is a few millimetres of paint.
            let level = super::road::crown_fade(setback, edge.length, flat)
                .0
                .min(super::road::crown_fade(edge.length - setback, edge.length, flat).0);
            Some(meshes.add(super::buildings::with_tangents(crossing_quad(
                edge.width,
                super::markings::CROSSING_DEPTH,
                level,
            ))))
        })
        .collect();

    Ribbons {
        roads,
        plates,
        crossings,
        paving,
        strips,
        slabs,
        courts,
        court,
        wall,
        hedge,
    }
}

/// A box whose UVs are its own size in metres, divided by `tile`.
///
/// `Cuboid`'s own mesh gives every face one repeat, which is right for a cube
/// and wrong for everything else: stretched to eight metres by one, the repeat
/// comes out eight times wider than it is tall. Rewriting the UVs off the
/// positions costs nothing — the normal says which two axes the face lies in,
/// and there are twenty-four vertices.
fn boundary_box(size: Vec3, tile: f32) -> Mesh {
    let mut mesh = Cuboid::from_size(size).mesh().build();
    let positions: Vec<[f32; 3]> = mesh
        .attribute(Mesh::ATTRIBUTE_POSITION)
        .and_then(|values| values.as_float3())
        .map(|slice| slice.to_vec())
        .unwrap_or_default();
    let normals: Vec<[f32; 3]> = mesh
        .attribute(Mesh::ATTRIBUTE_NORMAL)
        .and_then(|values| values.as_float3())
        .map(|slice| slice.to_vec())
        .unwrap_or_default();
    let uvs: Vec<[f32; 2]> = positions
        .iter()
        .zip(normals.iter())
        .map(|(at, normal)| {
            let (u, v) = if normal[1].abs() > 0.5 {
                (at[0], at[2])
            } else if normal[0].abs() > 0.5 {
                (at[2], at[1])
            } else {
                (at[0], at[1])
            };
            [u / tile, v / tile]
        })
        .collect();
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    super::buildings::with_tangents(mesh)
}

/// Metres of yard one repeat of the grit covers. The same number the gravelled
/// carriageways use, so a forecourt and a gravel lane are the same gravel.
const GRIT_TILE: f32 = super::GRIT_TILE;

/// How far a carriageway runs under the kerb beside it.
///
/// A hand's breadth, and no more — see the note in [`build_ribbons`] about
/// what a whole pavement's worth of it did on a street with no pavement.
const KERB_UNDERLAP: f32 = 0.45;

/// How high one street's carriageway is laid — see [`super::layer`], which
/// owns the whole stack and argues the millimetres.
fn carriageway_height(width: f32, id: super::roadgraph::EdgeId) -> f32 {
    super::layer::carriageway(width, id.0)
}

/// A lane no wider than one car, not arterial, and paved in setts or slabs.
///
/// Which is to say a Gasse: a thing an old town is mostly made of and a thing
/// that has no kerb, because there is no carriageway for a kerb to be the edge
/// of. Landshut's Altstadt has five and a half kilometres of it — the lanes
/// off the market, the churchyard paths, the passages between two courtyards —
/// and every metre of it was being built as a road: four metres of cobble, a
/// hundred-and-forty-millimetre kerb, three and a fifth metres of paving slab,
/// both sides. Where such a lane wanders, which is what a lane does, those
/// kerbs cross the open square at whatever angle the lane happens to arrive
/// at. The Martinsfriedhof — the churchyard round St. Martin, two ways and
/// three hundred and eighty-six metres of them — laid twenty-one kerbed
/// strips across a forty-five by twenty-eight metre yard.
///
/// So a flush lane is paved wall to wall in its own surface and gets no kerb
/// and no pavement. The corridor it reserves is unchanged, so the buildings
/// stand exactly where they did; what changes is that the ground between them
/// is one surface instead of three with steps between.
///
/// The width is `bake-city.py`'s `NARROWEST`, which is what that script gives
/// a way it has no better number for — and a footway is exactly the way it has
/// no better number for. The surface is the other half of the test and does
/// the real work: a four-metre *asphalt* lane is a residential street with
/// cars parked down it and it keeps its kerb. Nothing generated is affected —
/// `citygen` lays every street in asphalt — so this is a rule about towns read
/// off a map, which is the only place the shape it describes exists.
fn flush(edge: &super::roadgraph::RoadEdge) -> bool {
    edge.width <= NARROWEST_LANE
        && !edge.arterial
        && matches!(
            edge.surface,
            super::atlas::Surface::Sett | super::atlas::Surface::Slabs
        )
}

/// See [`flush`]. Kept in step with `tools/bake-city.py`'s `NARROWEST` by a
/// test against the committed atlas.
const NARROWEST_LANE: f32 = 4.0;

/// Lays the two pavements of one street.
///
/// A strip either side rather than a slab round a block, because a block on a
/// real map is not a rectangle. Where each of the four ends stops was decided
/// once, at startup, by [`mitre`]: a pavement is cut along the joint it shares
/// with the pavement of the street beside it, so the band turns every corner in
/// the town without either half straying into the other's carriageway.
///
/// Three draws a side. The walking surface is a mesh of its own because it is
/// the one shape here that is not a rectangle; the two upright kerb faces are
/// the shared unit face scaled, so however many streets are resident they cost
/// one batch between them.
#[allow(clippy::too_many_arguments)]
pub fn spawn_edge(
    commands: &mut Commands,
    kit: &StreetsideKit,
    ribbons: &Ribbons,
    kerb: &Handle<StandardMaterial>,
    id: super::roadgraph::EdgeId,
    edge: &RoadEdge,
    from: Vec2,
    to: Vec2,
    chunk: IVec2,
    range: f32,
) {
    let Ok(direction) = Dir2::new(to - from) else {
        return;
    };
    let normal = Vec2::new(-direction.y, direction.x);
    let yaw = direction.x.atan2(direction.y);
    let middle = from.midpoint(to);

    // The carriageway. Just off the ground so it wins the depth test against
    // the grass without z-fighting it.
    if let Some(mesh) = ribbons.roads.get(id.0 as usize) {
        commands.spawn((
            ChunkOf(chunk),
            Mesh3d(mesh.clone()),
            MeshMaterial3d(ribbons.material(edge.surface)),
            Transform::from_xyz(middle.x, carriageway_height(edge.width, id), middle.y)
                .with_rotation(Quat::from_rotation_y(yaw)),
        ));
    }
    let Some(strips) = ribbons.strips.get(id.0 as usize) else {
        return;
    };
    let visibility = bevy::camera::visibility::VisibilityRange {
        start_margin: 0.0..0.0,
        end_margin: range..(range * 1.05),
        use_aabb: false,
    };

    let half = edge.width * 0.5;
    for (index, side) in [(0usize, -1.0f32), (1, 1.0)] {
        let Some(strip) = strips[index].as_ref() else {
            continue;
        };

        // How high this pavement's surface is: a few millimetres proud of the
        // nominal kerb height to settle the depth test, and a slot of its own
        // on top of that. Two pavements really do overlap — on the outside of
        // a bend both of them run *past* the node, so the wedge between them
        // is covered twice, about two thousand times over in this town.
        // Coplanar, that wedge was one of the surfaces the player watched
        // flicker.
        //
        // The kerb faces below are scaled to the same number rather than to
        // `SIDEWALK_HEIGHT`, or the four millimetres between the two shows as
        // a sliver of daylight down the whole length of every gutter.
        let top = super::layer::FOOTWAY
            + super::layer::slot(id.0 * 2 + index as u32, super::layer::FOOTWAY_SLOTS);

        // The walking surface. Its mesh is already cut to shape and already
        // sits in the street's own frame, so all it wants is the middle of the
        // street and the way the street runs.
        commands.spawn((
            ChunkOf(chunk),
            Mesh3d(strip.footway.clone()),
            MeshMaterial3d(ribbons.slabs.clone()),
            Transform::from_xyz(middle.x, top, middle.y).with_rotation(Quat::from_rotation_y(yaw)),
            visibility.clone(),
        ));

        // The two upright faces. The one the carriageway sees looks back across
        // the road; the one behind looks out at whatever the pavement was cut
        // out of. Nothing between them has ever been seen: the walking surface
        // is the lid and the ground is the floor.
        for (offset, run, outward) in [
            (side * half, strip.kerb, -side),
            (side * (half + SIDEWALK_WIDTH), strip.back, side),
        ] {
            if run.1 < 0.4 {
                continue;
            }
            let at = middle + *direction * run.0 + normal * offset;
            // A face looks along its own local +Z. Turned to look across the
            // pavement, its local +X — the axis the length is scaled on — ends
            // up along the street, which is what the scale below assumes.
            let facing = normal * outward;
            commands.spawn((
                ChunkOf(chunk),
                Mesh3d(kit.face.clone()),
                MeshMaterial3d(kerb.clone()),
                Transform::from_xyz(at.x, 0.0, at.y)
                    .with_rotation(Quat::from_rotation_y(facing.x.atan2(facing.y)))
                    .with_scale(Vec3::new(run.1, top, 1.0)),
                visibility.clone(),
            ));
        }

        // And the step the player climbs. Inside the mitred outline rather than
        // on it — see [`Strip::body`].
        if strip.body.1 < 1.0 {
            continue;
        }
        let at =
            middle + *direction * strip.body.0 + normal * (side * (half + SIDEWALK_WIDTH * 0.5));
        commands.spawn((
            ChunkOf(chunk),
            Transform::from_xyz(at.x, SIDEWALK_HEIGHT * 0.5, at.y)
                .with_rotation(Quat::from_rotation_y(yaw)),
            avian3d::prelude::RigidBody::Static,
            avian3d::prelude::Collider::cuboid(SIDEWALK_WIDTH, SIDEWALK_HEIGHT, strip.body.1),
        ));
    }

    fill_gaps(commands, ribbons, id, chunk, &visibility);
}

/// How high a forecourt is laid.
///
/// *Under* the road bed, not over it — see [`super::layer`]. A gap is held nine
/// metres clear of a crossing but only half a metre clear of a bend, and a
/// ribbon runs half its own width past every node it ends at, so a forecourt
/// beside a kink in a street can find itself under the neighbouring
/// carriageway. Laid lower, the carriageway simply wins the depth test and the
/// forecourt is not there; laid higher, the two would fight, and a shimmering
/// rectangle of gravel over a road is a great deal more obvious than a missing
/// yard.
///
/// The slot is because two forecourts overlap too, wherever the frontage runs
/// of two streets cross behind a corner building.
fn court_height(id: super::roadgraph::EdgeId, index: usize) -> f32 {
    super::layer::FORECOURT
        + super::layer::slot(id.0 * 3 + index as u32, super::layer::FORECOURT_SLOTS)
}

/// Fills the holes the marcher left in one street's frontage.
///
/// A gravelled forecourt, and across the back of the pavement a wall, a hedge
/// or nothing. Everything here is a mesh built at startup — the forecourt quads
/// in [`build_ribbons`], the wall and the hedge as one shared unit cube each —
/// so however many times a chunk comes back, nothing is added to
/// `Assets<Mesh>`.
fn fill_gaps(
    commands: &mut Commands,
    ribbons: &Ribbons,
    id: super::roadgraph::EdgeId,
    chunk: IVec2,
    visibility: &bevy::camera::visibility::VisibilityRange,
) {
    let Some(courts) = ribbons.courts.get(id.0 as usize) else {
        return;
    };
    for (index, court) in courts.iter().enumerate() {
        let gap = &court.gap;
        let turn = Quat::from_rotation_y(gap.yaw);
        // The quad runs back from the building line, away from the street. Its
        // local +Z faces the street, so half its depth *against* +Z is the
        // middle of it.
        let middle = gap.centre + gap.outward * (FORECOURT * 0.5);
        commands.spawn((
            ChunkOf(chunk),
            Mesh3d(court.ground.clone()),
            MeshMaterial3d(ribbons.court.clone()),
            Transform::from_xyz(middle.x, court_height(id, index), middle.y).with_rotation(turn),
            visibility.clone(),
        ));

        let (Some(mesh), Some(kind)) = (court.boundary.as_ref(), gap.boundary) else {
            continue;
        };
        let material = match kind {
            Boundary::Wall => &ribbons.wall,
            Boundary::Hedge => &ribbons.hedge,
        };
        // On the line itself, so it reads as the back of the pavement rather
        // than as a fence somebody put up in a field. The box is already the
        // right size and is centred on its own middle in all three axes, hence
        // the half-height and the half thickness here and no scale at all on
        // the transform — which also keeps Avian out of the argument about
        // whether a collider follows one.
        let at = gap.centre + gap.outward * (BOUNDARY_THICK * 0.5);
        commands.spawn((
            ChunkOf(chunk),
            Mesh3d(mesh.clone()),
            MeshMaterial3d(material.clone()),
            Transform::from_xyz(at.x, gap.height * 0.5, at.y).with_rotation(turn),
            // Solid, because a wall you walk through is worse than no wall.
            avian3d::prelude::RigidBody::Static,
            avian3d::prelude::Collider::cuboid(gap.span, gap.height, BOUNDARY_THICK),
            visibility.clone(),
        ));
    }
}

/// Paves a crossing — see [`plate`], which cuts it.
///
/// Nothing at all at a bend, which is nine nodes in ten: two ribbons meeting
/// nearly in line already overlap by a half-width there, and what the square
/// this replaced was doing was paving the verge on both sides of every curved
/// street in the town.
pub fn spawn_junction(
    commands: &mut Commands,
    ribbons: &Ribbons,
    node: super::roadgraph::NodeId,
    at: Vec2,
    surface: super::atlas::Surface,
    chunk: IVec2,
) {
    let Some(Some(mesh)) = ribbons.plates.get(node.0 as usize) else {
        return;
    };
    commands.spawn((
        ChunkOf(chunk),
        Mesh3d(mesh.clone()),
        // Paved as the widest arm is. A junction between a cobbled square and
        // a tarmac street is one or the other, and the bigger road is the one
        // whose surfacing gang got there.
        MeshMaterial3d(ribbons.material(surface)),
        // *Over* every arm's own ribbon, which is the one thing here that runs
        // the other way round from before. The plate is cut to the crossing
        // now, so what a junction shows is one surface laid by one gang, and
        // not four rectangles overlapping at angles with a different paving on
        // each and a millimetre between them.
        Transform::from_xyz(at.x, super::layer::JUNCTION, at.y),
    ));
}

/// Which district a point of a real town behaves like.
///
/// Read off the two things an extract actually knows: how far from the middle
/// it is, and whether the street is a main road.
pub(crate) fn district_at(at: Vec2, half_extent: f32, arterial: bool) -> District {
    let out = at.length() / half_extent.max(1.0);
    match out {
        r if r < CORE && arterial => District::Downtown,
        r if r < CORE => District::Midtown,
        r if r < INNER && arterial => District::Midtown,
        r if r < INNER => District::Residential,
        _ if arterial => District::Residential,
        _ => District::Industrial,
    }
}

/// Is something `radius` across, standing at `at`, clear of every building?
///
/// The building's *rotated* box, which is why this lives here rather than at
/// the caller: an atlas building's `footprint` is measured in its own street's
/// frame and stands at whatever angle that street runs at, so an axis-aligned
/// test against the rectangle is a test against a rectangle nothing is.
///
/// The broad phase makes no assumption about how a block's `area` was built,
/// and that is deliberate. Two of the three places that build one circumscribe
/// it; the third — the back-yard sheds in [`lots`] — stores the footprint
/// itself, which for a shed standing at its street's angle is a box its own
/// walls reach outside of, and which is also the only thing that tells a shed
/// from a terrace house once they are blocks (`core::survey` reads exactly
/// that). So the reject grows `area` by its own half-diagonal, which bounds
/// anything that can be turned inside it however it was written down.
///
/// Asked by `world::monument`, which has to stand a fountain on a pavement
/// without standing it in somebody's front room.
pub fn room_for(layout: &CityLayout, at: Vec2, radius: f32) -> bool {
    let thing = Oblong {
        centre: at,
        axis: Vec2::X,
        half: Vec2::splat(radius),
    };
    !layout.blocks.iter().any(|block| {
        let reach = radius + block.area.size().length() * 0.5;
        let near = Rect::new(
            block.area.min - Vec2::splat(reach),
            block.area.max + Vec2::splat(reach),
        );
        let inside =
            at.x >= near.min.x && at.x <= near.max.x && at.y >= near.min.y && at.y <= near.max.y;
        inside
            && block.buildings.iter().any(|building| {
                let yaw = building.facing.unwrap_or(0.0);
                // The convention the whole of `buildings` reads: a yaw of
                // theta sends the building's local +Z outward across the
                // pavement, so its frontage runs along +X turned by theta.
                let axis = Vec2::new(yaw.cos(), -yaw.sin());
                Oblong {
                    centre: building.footprint.center(),
                    axis,
                    half: building.footprint.size() * 0.5,
                }
                .clashes_with(&thing, 0.0)
            })
    })
}

/// A rectangle with a direction: a building's plot, or a road's corridor.
///
/// Both are the same shape and neither is axis-aligned, which is the whole
/// reason this exists. A generated city could ask "is this lot inside that
/// block?" because its blocks were rectangles on the map; a real town has
/// streets meeting at every angle there is, and a plot that faces one of them
/// squarely sits at some arbitrary angle to the next.
#[derive(Clone, Copy)]
struct Oblong {
    centre: Vec2,
    /// Unit vector along the local X — the frontage of a plot, the run of a
    /// road.
    axis: Vec2,
    /// Half the extent along that axis and across it.
    half: Vec2,
}

impl Oblong {
    fn across(&self) -> Vec2 {
        Vec2::new(-self.axis.y, self.axis.x)
    }

    /// How far this reaches along `n`, from its own middle.
    fn reach(&self, n: Vec2) -> f32 {
        self.half.x * self.axis.dot(n).abs() + self.half.y * self.across().dot(n).abs()
    }

    /// The point on this rectangle nearest `at` — `at` itself if it is inside
    /// one. The measurement a distance to a wall is made of.
    fn nearest(&self, at: Vec2) -> Vec2 {
        let half = self.half.abs();
        let away = at - self.centre;
        let local = Vec2::new(away.dot(self.axis), away.dot(self.across())).clamp(-half, half);
        self.centre + self.axis * local.x + self.across() * local.y
    }

    /// Do the two overlap by more than `margin` in every direction?
    ///
    /// The separating-axis test: two convex shapes miss each other if there is
    /// one direction they do not overlap in, and for two rectangles the only
    /// directions worth trying are their four sides. `margin` is what lets a
    /// building stand with its front wall exactly on the edge of the pavement,
    /// which is where a building goes, without that counting as standing in the
    /// road.
    fn clashes_with(&self, other: &Oblong, margin: f32) -> bool {
        let between = other.centre - self.centre;
        ![self.axis, self.across(), other.axis, other.across()]
            .into_iter()
            .any(|n| between.dot(n).abs() + margin >= self.reach(n) + other.reach(n))
    }
}

/// How deep into the tarmac a corner has to reach before it is in the road.
///
/// Not zero, and it cannot be: a plot is placed with its front wall exactly on
/// the corridor's edge, so at nought every single building in the town would
/// reject itself against the street it faces. A hand's width of slack passes
/// that and still catches the failure this is here for — the corner of a
/// house standing out in a *second* street that happens to run past the back
/// of it, which nothing checked at all before, because the only clash test
/// there was compared buildings against other buildings.
const IN_THE_ROAD: f32 = 0.20;

/// How far onto another street's tarmac a pavement has to reach before it is
/// that street's ground rather than its own.
///
/// Much looser than [`IN_THE_ROAD`], and it has to be: a mitred pavement ends
/// exactly on the kerb line of the street it gives way to, so at a hand's width
/// every pavement in the town would reject itself at both ends. Over a metre in
/// is not a corner touching a corner, it is one street's pavement laid down the
/// middle of another.
const PAVED_OVER: f32 = 1.2;

/// How far a landmark may stand into the game's idea of a carriageway.
///
/// Six metres, against the hand's width a house gets, and the asymmetry is the
/// point: the church is measured and the road is guessed.
const LANDMARK_IN_THE_ROAD: f32 = 6.0;

/// Every road, filed by cell, so a candidate plot only tests the handful of
/// streets that could possibly be under it.
///
/// Without this the check is every plot against every road: six thousand times
/// two thousand for Landshut, which is thirteen million tests to place a town.
/// Every carriageway in the town, so anything standing up can ask whether it is
/// standing in one.
///
/// This existed already, built inside `lots` and thrown away, and it was the
/// only "is this in the road?" test in the game. Every furniture spawner
/// meanwhile re-derived "half a width and a bit" from its own edge and asked
/// nobody — which is why a fifth of the street-name plates and a fifth of the
/// traffic signals stood in the crossing carriageway, and why raising the lamp
/// density without this would have put a hundred and thirty-five posts of nine
/// hundred in the road.
#[derive(Resource)]
pub struct Corridors(HashMap<(i32, i32), Vec<(super::roadgraph::EdgeId, Oblong)>>);

impl Corridors {
    pub fn build(layout: &CityLayout) -> Self {
        Self(corridors(layout))
    }

    /// Is something standing where *another* street's pavement will be?
    ///
    /// The corridor rather than the carriageway — tarmac and a pavement either
    /// side — because this is asked by things that belong on a carriageway and
    /// need to know they are not under somebody else's kerb. A parked car is
    /// the case it exists for: cars are placed once at startup and the kerb
    /// they are parked against arrives with its chunk a second later, so a car
    /// overlapping one is not a car in a wall, it is a *static collider
    /// appearing inside a dynamic body*. Avian resolves that the only way it
    /// can, and the patrol has caught it twice: parked cars leaving the ground
    /// at fourteen metres a second.
    pub fn under_another_kerb(&self, at: Vec2, radius: f32, own: super::roadgraph::EdgeId) -> bool {
        let thing = Oblong {
            centre: at,
            axis: Vec2::X,
            half: Vec2::splat(radius),
        };
        let cell = ((at.x / CELL).floor() as i32, (at.y / CELL).floor() as i32);
        (-1..=1).any(|dx| {
            (-1..=1).any(|dz| {
                self.0.get(&(cell.0 + dx, cell.1 + dz)).is_some_and(|near| {
                    near.iter()
                        .any(|(id, road)| *id != own && thing.clashes_with(road, 0.0))
                })
            })
        })
    }

    /// Is something `radius` across, standing at `at`, on a carriageway?
    ///
    /// The carriageway, not the corridor: the corridor is the tarmac *and* a
    /// pavement either side, and a pavement is exactly where street furniture
    /// belongs. A lamp behind its own kerb clears its own tarmac by its own
    /// set-back, so this needs no notion of which street asked.
    pub fn in_the_road(&self, at: Vec2, radius: f32) -> bool {
        let thing = Oblong {
            centre: at,
            axis: Vec2::X,
            half: Vec2::splat(radius),
        };
        let cell = ((at.x / CELL).floor() as i32, (at.y / CELL).floor() as i32);
        (-1..=1).any(|dx| {
            (-1..=1).any(|dz| {
                self.0.get(&(cell.0 + dx, cell.1 + dz)).is_some_and(|near| {
                    near.iter().any(|(_, road)| {
                        thing.clashes_with(
                            &Oblong {
                                centre: road.centre,
                                axis: road.axis,
                                half: Vec2::new(road.half.x, road.half.y - SIDEWALK_WIDTH),
                            },
                            0.0,
                        )
                    })
                })
            })
        })
    }
}

/// Every wall in the town, filed by cell, so something standing on a pavement
/// can ask how much room it has before the building behind it.
///
/// The sibling of [`Corridors`] and built beside it, for the same reason: it
/// is a fact about the whole layout, and re-deriving it inside a spawner that
/// sees one street at a time is how a spawner ends up guessing.
///
/// Guessing is exactly what went wrong. A pavement is [`SIDEWALK_WIDTH`] wide
/// by the layout's own rule — `corridors` reserves it either side of every
/// carriageway and no *generated* building may stand on it — so the room in
/// front of a wall looks like a constant, and a constant is what the street
/// trees used. A town read off a map keeps its real houses where the map put
/// them: [`lots`] only refuses a mapped building that stands more than a metre
/// into the *carriageway*, so along the Altstadt the wall is at the kerb and
/// there is no pavement to have room on. The constant said 2.35 m and the
/// Neustadt said none, and the difference was a plane tree inside a first
/// floor.
#[derive(Resource)]
pub struct Frontages(HashMap<(i32, i32), Vec<Oblong>>);

impl Frontages {
    pub fn build(layout: &CityLayout) -> Self {
        let mut filed: HashMap<(i32, i32), Vec<Oblong>> = HashMap::default();
        for block in &layout.blocks {
            for building in &block.buildings {
                // The convention the whole of `buildings` reads: `facing` turns
                // +Z out towards the street, so local +X — the frontage — is
                // the axis. A block's own buildings have no `facing` and their
                // footprint is a rectangle on the map, which is what a yaw of
                // nought gives.
                let yaw = building.facing.unwrap_or(0.0);
                file(
                    &mut filed,
                    Oblong {
                        centre: building.footprint.center(),
                        axis: Vec2::new(yaw.cos(), -yaw.sin()),
                        half: building.footprint.size() * 0.5,
                    },
                );
            }
        }
        Self(filed)
    }

    /// Every wall within `limit` of `at`: which way it lies and how far off it
    /// stands, handed one at a time to `each`.
    ///
    /// Every one of them rather than the nearest, because a tree on a corner
    /// has two and the one that decides how big it may be is not always the
    /// closer: a crown is not round, and it can reach further towards the wall
    /// behind it than towards the one beside it. A point *inside* a building
    /// comes back at nought with no direction to speak of.
    pub fn near(&self, at: Vec2, limit: f32, mut each: impl FnMut(Vec2, f32)) {
        let (low, high) = (
            cell_of(at - Vec2::splat(limit)),
            cell_of(at + Vec2::splat(limit)),
        );
        for x in low.0..=high.0 {
            for z in low.1..=high.1 {
                for wall in self.0.get(&(x, z)).into_iter().flatten() {
                    let away = wall.nearest(at) - at;
                    let off = away.length();
                    if off <= limit {
                        each(away.normalize_or_zero(), off);
                    }
                }
            }
        }
    }

    /// How far off the nearest wall is, looking no further than `limit`.
    ///
    /// `None` where there is nothing that near, which is the answer on a
    /// bridge, along a park and out in the fields.
    pub fn room(&self, at: Vec2, limit: f32) -> Option<f32> {
        let mut nearest = None::<f32>;
        self.near(at, limit, |_, off| {
            nearest = Some(nearest.map_or(off, |best: f32| best.min(off)));
        });
        nearest
    }
}

fn corridors(layout: &CityLayout) -> HashMap<(i32, i32), Vec<(super::roadgraph::EdgeId, Oblong)>> {
    let mut filed: HashMap<(i32, i32), Vec<(super::roadgraph::EdgeId, Oblong)>> =
        HashMap::default();
    for (edge_id, edge) in layout.graph.edges().enumerate() {
        let edge_id = super::roadgraph::EdgeId(edge_id as u32);
        let a = layout.graph.node(edge.a).pos;
        let b = layout.graph.node(edge.b).pos;
        let Ok(direction) = Dir2::new(b - a) else {
            continue;
        };
        // The corridor is the carriageway and the pavement either side of it:
        // the ground a building may not stand on.
        let road = Oblong {
            centre: a.midpoint(b),
            axis: *direction,
            half: Vec2::new(edge.length * 0.5, edge.width * 0.5 + SIDEWALK_WIDTH),
        };
        // Filed into every cell its bounding box touches, which for a long
        // street is a lot of cells and for a stub is one.
        let extent = Vec2::new(road.reach(Vec2::X), road.reach(Vec2::Y));
        let low = ((road.centre - extent) / CELL).floor().as_ivec2();
        let high = ((road.centre + extent) / CELL).floor().as_ivec2();
        for x in low.x..=high.x {
            for z in low.y..=high.y {
                filed.entry((x, z)).or_default().push((edge_id, road));
            }
        }
    }
    filed
}

/// Everything a real town gets built along its streets.
///
/// Returns one [`Block`] per building — unpaved, because the pavement is laid
/// by [`spawn_edge`] instead — which is what lets every downstream spawner,
/// from the facade shells to the geraniums, take a real town without knowing
/// there is one.
pub fn lots(
    layout: &CityLayout,
    seed: u64,
    style: CityStyle,
    // The town's real buildings, already turned into blocks by
    // `atlas::footprints`. They are laid down first and filed into the clash
    // grid, and the terrace marcher then fills what is left — so where OSM
    // knows a street, the street is the real one, and where it does not, an
    // invented terrace stands rather than a hole.
    //
    // There is no separate "is this side covered?" pass and there does not need
    // to be: a terrace is already tested as a whole against everything placed,
    // and it already shortens from its far end rather than losing a tooth.
    // Real buildings are simply the first things placed.
    real: Vec<Block>,
) -> (Vec<Block>, Frontage) {
    let mut rng = crate::core::rng::stream_for(seed, crate::core::rng::stream::BUILDINGS);
    // A second stream, and it has to be second. What goes across a gap is
    // decided *inside* the walk down each street, so drawing it from the
    // marcher's own stream would shift every frontage after it — the exact
    // failure `core::rng` opens with, and it would rebuild the whole town from
    // an unchanged seed.
    let mut yards = crate::core::rng::stream_for(seed, crate::core::rng::stream::YARDS);
    let mut blocks = Vec::new();
    // Named for what it holds rather than for the type, because a few lines
    // down `frontage` is already the width of one plot.
    let mut holes = Frontage {
        gaps: vec![Vec::new(); layout.graph.edge_count()],
    };
    // Everything placed so far, bucketed by cell. A terrace is tested against
    // its own footprint rather than against a circle round its middle — see
    // [`Placed`].
    let mut taken: HashMap<(i32, i32), Vec<Oblong>> = HashMap::default();
    let roads = corridors(layout);
    let scale = style.lot_scale();

    // Nor on the ground the map has marked out for something else. A pitch, a
    // playground and a car park are flat open ground that a marcher would
    // happily run a terrace across, and they are exactly the "empty" the town
    // was said to be full of — empty because something is deliberately there.
    // Parks and woods are left out of this: they are planted rather than
    // built on, and their outlines are ragged enough that a bounding box round
    // one would sterilise the streets beside it.
    for ground in &layout.grounds {
        use super::atlas::GroundKind;
        if !matches!(
            ground.kind,
            GroundKind::Pitch | GroundKind::Playground | GroundKind::Parking | GroundKind::Cemetery
        ) {
            continue;
        }
        let size = ground.bounds.size();
        if size.x < 1.0 || size.y < 1.0 {
            continue;
        }
        file(
            &mut taken,
            Oblong {
                centre: ground.bounds.center(),
                axis: Vec2::X,
                half: size * 0.5,
            },
        );
    }

    // The river goes in first, as the thing nothing may be built on. It is
    // filed into the same grid the buildings are, so a footprint in the Isar
    // and a terrace in the Isar are rejected by the test that already exists
    // rather than by a second one written for water.
    for arm in &layout.waters {
        for pair in arm.points.windows(2) {
            let (from, to) = (pair[0], pair[1]);
            let Ok(axis) = Dir2::new(to - from) else {
                continue;
            };
            file(
                &mut taken,
                Oblong {
                    centre: from.midpoint(to),
                    axis: *axis,
                    half: Vec2::new(from.distance(to), arm.width) * 0.5,
                },
            );
        }
    }

    let mut mapped = 0usize;
    let mut in_the_way = 0usize;
    let mut parts = 0usize;
    for mut block in real {
        // A real building arrives as one block of one or more parts — the
        // rectangles its polygon was cut into at bake time, sharing one
        // height, one palette and one kind — and every part is tested and
        // filed on its own. Filing only the first, which is what this did when
        // a building was one box, left an L-wing and a courtyard block's three
        // other sides invisible to the marcher, which then ran a terrace
        // straight through them.
        //
        // The parts of one building are not tested against each other: they
        // touch along the cuts, and touching is the point.
        let mut kept = Vec::with_capacity(block.buildings.len());
        for building in &block.buildings {
            let building = *building;
            let yaw = building.facing.unwrap_or(0.0);
            let plot = Oblong {
                centre: building.footprint.center(),
                // `facing` turns +Z outwards, so local +X — the frontage — is the
                // way the street runs.
                axis: Vec2::new(yaw.cos(), -yaw.sin()),
                half: building.footprint.size() * 0.5,
            };
            // A real building can still be standing in the game's road, and it is
            // the road that is wrong: a carriageway width here is guessed from the
            // `lanes` tag at three metres a lane, and a medieval market street is
            // narrower between its houses than its traffic lanes imply. Measured,
            // 425 of Landshut's 2629 footprints have a corner inside one. The
            // patrol found it before this test did — it walked one junction in
            // forty seconds and then reported that the player had stopped moving.
            //
            // Against the tarmac rather than the corridor, and with a metre of
            // slack, because a real house genuinely does stand on the back of the
            // pavement and that is not the failure. Whatever is dropped here, the
            // terrace marcher fills.
            // How far into the game's idea of a road this one may stand.
            //
            // A landmark gets a great deal more room than a house, and the reason
            // is which of the two is guessed. A carriageway width here comes off
            // the `lanes` tag at three metres a lane; St. Martin's footprint comes
            // off the church. At a house's tolerance the test threw away the
            // basilica, four more churches and the Wittelsbacherturm — the
            // skyline, in other words — because a medieval street is narrower
            // between its walls than its traffic lanes imply.
            let tolerance = match building.kind {
                // A gate is *supposed* to be in the road — that is what a gate is,
                // the street runs under it — so it is not asked whether it is in
                // one. It was left out of the town entirely for as long as it
                // would have been drawn as a solid box, which across a carriageway
                // is a wall the traffic piles up behind. `world::gate` builds the
                // hole, so it can come back.
                BuildingKind::Gate => f32::NEG_INFINITY,
                // A church and a tower are not tested at all. St. Martin has stood
                // where it stands since 1500 and its footprint is measured off the
                // building; the carriageway it appears to be standing in is a
                // guess off the `lanes` tag at three metres a lane. At six metres
                // of tolerance the test still threw away the basilica and the
                // Wittelsbacherturm — which is not the church being in the way, it
                // is the road being wrong about how wide a medieval market street
                // is between its walls.
                BuildingKind::Church | BuildingKind::Cathedral | BuildingKind::Tower => {
                    f32::NEG_INFINITY
                }
                // A big civic block is a different case: it is a modern building on
                // a modern plot, so if it reads as standing in a street then one of
                // the two is wrong and it is not obviously the street.
                BuildingKind::TownHall | BuildingKind::Museum => LANDMARK_IN_THE_ROAD,
                _ => 1.0,
            };
            if tolerance.is_finite() && on_the_carriageway(&roads, &plot, tolerance) {
                in_the_way += 1;
                continue;
            }
            file(&mut taken, plot);
            kept.push(building);
            parts += 1;
        }
        if kept.is_empty() {
            continue;
        }
        // The building it is now, not the building it was.
        //
        // Parts are dropped one at a time, and for seventeen of Landshut's
        // buildings the one that goes is the *first* — the largest part, the
        // one the bake emitted as the building and everything a building has
        // exactly one of hangs off. What is left standing is its wings, and
        // wings carry `annex`, so the survivor had no door, no sign, no room
        // behind the door and nowhere to hang its own name. Whatever is left
        // of a building, the largest piece of it is the building.
        if kept.iter().all(|building| building.annex) {
            kept[0].annex = false;
        }
        block.buildings = kept;
        blocks.push(block);
        mapped += 1;
    }

    for run in runs(layout) {
        let total = run.total();
        for side in [-1.0f32, 1.0] {
            // Where the run may build: everything except what a crossing at
            // either end needs kept clear. A bend needs nothing, and a bend is
            // now *inside* a run rather than the end of one.
            let head = run.clearance(layout, true);
            let tail = run.clearance(layout, false);
            if total - head - tail < FRONTAGE.0 * scale {
                continue;
            }

            let mut along = head;
            while along < total - tail {
                // How far this terrace can run before the street has turned
                // out from under it. Everything in a terrace stands on one
                // straight line, so the line has to be one the street actually
                // follows.
                let Some(terrace) = run.terrace(along, total - tail) else {
                    break;
                };
                if terrace.span < FRONTAGE.0 * scale {
                    along += CHORD_STEP;
                    continue;
                }

                // One depth for the whole row, so the backs line up and the
                // roof planes carry across a party wall instead of stepping.
                let depth = rng.random_range(DEPTH.0..DEPTH.1);
                // The building line clears the widest carriageway the terrace
                // stands along, not the one under its first house.
                let line = terrace.line + depth * 0.5;
                let normal = Vec2::new(-terrace.axis.y, terrace.axis.x);
                // A mesh's +Z faces the street it stands on, which is the way
                // back across the pavement.
                let yaw = (-normal.x * side).atan2(-normal.y * side);

                // Test the whole row at once, and shorten it from the far end
                // rather than losing a house out of the middle of it. A tooth
                // missing from a terrace is a hole in the street wall; a
                // terrace that stops early is a corner.
                let mut span = terrace.span;
                let mut fits = false;
                for _ in 0..4 {
                    if span < FRONTAGE.0 * scale {
                        break;
                    }
                    let block = Oblong {
                        centre: terrace.at + terrace.axis * (span * 0.5) + normal * (side * line),
                        axis: terrace.axis,
                        half: Vec2::new(span, depth) * 0.5,
                    };
                    if !in_a_road(&roads, &block) && !clashes(&taken, &block, CLEARANCE_GAP) {
                        fits = true;
                        break;
                    }
                    span *= 0.62;
                }
                if !fits {
                    along += terrace.span.max(CHORD_STEP);
                    continue;
                }

                // Fill the row. Party walls: no reveal between two houses, and
                // no clash test between them either, because touching is the
                // whole point and an isotropic circle round each one cannot
                // tell "beside me, where we share a wall" from "behind me, on
                // the next street".
                let mut across = 0.0f32;
                let mut houses = 0usize;
                while across < span {
                    let frontage =
                        (rng.random_range(FRONTAGE.0..FRONTAGE.1) * scale).min(span - across);
                    if frontage < FRONTAGE.0 * scale * 0.6 {
                        break;
                    }
                    let centre = terrace.at
                        + terrace.axis * (across + frontage * 0.5)
                        + normal * (side * line);
                    let district = district_at(centre, layout.half_extent, terrace.arterial);
                    let (low, high) = style.heights(district.height_range());
                    let height = rng.random_range(low..high);
                    // The footprint is read in the site's own frame — frontage
                    // across, depth back — because `Building::facing` is set.
                    // It is never a rectangle on the map, and nothing treats it
                    // as one.
                    let half = Vec2::new(frontage, depth) * 0.5;
                    blocks.push(Block {
                        // Only ever read for filing this into a chunk and for
                        // the minimap, both of which want a world box round it.
                        area: Rect::new(
                            centre - Vec2::splat(half.length()),
                            centre + Vec2::splat(half.length()),
                        ),
                        paved: false,
                        district,
                        buildings: vec![Building {
                            footprint: Rect::new(centre - half, centre + half),
                            facing: Some(yaw),
                            height,
                            palette: rng.random_range(0..PALETTE_SIZE),
                            kind: kind_for(&mut rng, district, terrace.arterial),
                            roof: None,
                            ground: 0.0,
                            annex: false,
                            portrait: Default::default(),
                            name: None,
                        }],
                        vacants: Vec::new(),
                        arterial: [terrace.arterial; 4],
                        quarter: None,
                    });
                    across += frontage;
                    houses += 1;

                    // And what is behind it. A town built only along its
                    // frontages has a hole in the middle of every block, and
                    // the holes are enormous: the gap between two streets in
                    // Landshut is about a hundred and fifty metres and a plot
                    // is twenty deep. What is actually back there is the back
                    // of the town — a workshop, a coach house, a lock-up, an
                    // extension somebody built in the sixties.
                    let mut back =
                        terrace.line + depth + yards.random_range(BACKYARD.0..BACKYARD.1);
                    for _ in 0..OUTBUILDINGS {
                        if yards.random_range(0.0..1.0) > BACK_BUILT {
                            break;
                        }
                        let wide = frontage * yards.random_range(BACK_SPAN.0..BACK_SPAN.1);
                        let deep = yards.random_range(BACK_DEPTH.0..BACK_DEPTH.1);
                        // Never past the back land the rest of the world
                        // believes in: beyond it the ground has stopped being
                        // exactly zero and a hard-written y is a lie.
                        if back + deep > super::BACKLAND {
                            break;
                        }
                        let at = terrace.at
                            + terrace.axis
                                * (across - frontage * 0.5 + yards.random_range(-2.0..2.0))
                            + normal * (side * (back + deep * 0.5));
                        let shape = Oblong {
                            centre: at,
                            axis: terrace.axis,
                            half: Vec2::new(wide, deep) * 0.5,
                        };
                        // Advance past this slot whether or not it is built on,
                        // so a rejected outbuilding does not push the next one
                        // further into the field.
                        back += deep + yards.random_range(BACKYARD.0..BACKYARD.1);
                        if in_a_road(&roads, &shape) || clashes(&taken, &shape, CLEARANCE_GAP) {
                            continue;
                        }
                        taken.entry(cell_of(at)).or_default().push(shape);

                        let half = Vec2::new(wide, deep) * 0.5;
                        blocks.push(Block {
                            area: Rect::new(at - half, at + half),
                            paved: false,
                            district,
                            buildings: vec![Building {
                                footprint: Rect::new(at - half, at + half),
                                facing: Some(yaw),
                                // One or two storeys, whatever the street in
                                // front is: this is a shed, not a second house.
                                height: yards.random_range(BACK_HEIGHT.0..BACK_HEIGHT.1),
                                palette: yards.random_range(0..PALETTE_SIZE),
                                kind: BuildingKind::Apartments,
                                roof: None,
                                ground: 0.0,
                                annex: false,
                                portrait: Default::default(),
                                name: None,
                            }],
                            vacants: Vec::new(),
                            arterial: [false; 4],
                            quarter: None,
                        });
                    }
                }

                if houses == 0 {
                    along += CHORD_STEP;
                    continue;
                }
                // File the row itself, once, under every cell it touches.
                let built = Oblong {
                    centre: terrace.at + terrace.axis * (across * 0.5) + normal * (side * line),
                    axis: terrace.axis,
                    half: Vec2::new(across, depth) * 0.5,
                };
                file(&mut taken, built);
                along += across;

                // A gap between two rows, and it is punctuation rather than
                // noise: a gate, a yard entrance, a passage through to the
                // back. Rolled once per terrace instead of once per house,
                // because rolled per house it broke the street wall into
                // single teeth — six runs in ten were one building long.
                if along < total - tail && rng.random_range(0.0..1.0) < HOLE {
                    let span = rng.random_range(HOLE_WIDTH.0..HOLE_WIDTH.1);
                    let Some((at, axis, edge, _, gap_line)) = run.at(along + span * 0.5) else {
                        break;
                    };
                    let normal = Vec2::new(-axis.y, axis.x);
                    let outward = normal * side;
                    let centre = at + outward * gap_line;
                    let gap = Gap {
                        centre,
                        yaw: (-normal.x * side).atan2(-normal.y * side),
                        outward,
                        span,
                        boundary: if yards.random_range(0.0..1.0) < OPENING {
                            None
                        } else if yards.random_range(0.0..1.0) < 0.45 {
                            Some(Boundary::Hedge)
                        } else {
                            Some(Boundary::Wall)
                        },
                        height: yards.random_range(BOUNDARY_HEIGHT.0..BOUNDARY_HEIGHT.1),
                    };
                    // Wide enough to be a yard, and not standing in a street
                    // that happens to run behind this one.
                    let yard = Oblong {
                        centre: centre + outward * (FORECOURT * 0.5),
                        axis,
                        half: Vec2::new(span, FORECOURT) * 0.5,
                    };
                    if span >= FORECOURT_MIN && !in_a_road(&roads, &yard) {
                        holes.gaps[edge.0 as usize].push(gap);
                    }
                    along += span;
                }
            }
        }
    }

    info!(
        "{mapped} of the town's buildings are its own, in {parts} parts ({in_the_way} \
         parts stood in a street and were left out); {} more were invented to fill \
         what the map does not know",
        blocks.len() - mapped
    );
    (blocks, holes)
}

/// Which cell of the clash grid a point falls in.
fn cell_of(at: Vec2) -> (i32, i32) {
    ((at.x / CELL).floor() as i32, (at.y / CELL).floor() as i32)
}

/// Files a shape under every cell its extent reaches.
///
/// Under *every* cell, not just the one its middle is in: a terrace is up to
/// ninety metres long and the grid is twenty, so filing it by its centre and
/// looking it up in the eight cells around that would miss two thirds of it.
fn file(taken: &mut HashMap<(i32, i32), Vec<Oblong>>, shape: Oblong) {
    let reach = shape.half.x.abs() + shape.half.y.abs();
    let (low, high) = (
        cell_of(shape.centre - Vec2::splat(reach)),
        cell_of(shape.centre + Vec2::splat(reach)),
    );
    for x in low.0..=high.0 {
        for z in low.1..=high.1 {
            taken.entry((x, z)).or_default().push(shape);
        }
    }
}

/// Does this shape stand in something already built?
fn clashes(taken: &HashMap<(i32, i32), Vec<Oblong>>, shape: &Oblong, margin: f32) -> bool {
    let reach = shape.half.x.abs() + shape.half.y.abs();
    let (low, high) = (
        cell_of(shape.centre - Vec2::splat(reach)),
        cell_of(shape.centre + Vec2::splat(reach)),
    );
    for x in low.0..=high.0 {
        for z in low.1..=high.1 {
            if taken
                .get(&(x, z))
                .is_some_and(|near| near.iter().any(|other| shape.clashes_with(other, margin)))
            {
                return true;
            }
        }
    }
    false
}

// ------------------------------------------------------------- terraces ----

/// The longest a single straight terrace may run, in metres.
///
/// A real street wall is not infinitely long even where the street is straight:
/// it steps, it changes hands, a passage goes through. Ninety metres is about
/// eight houses, which is a block side in an old town.
const TERRACE_MAX: f32 = 90.0;

/// How far the street may wander from the straight line its terrace stands on.
///
/// This is what turns a curve into architecture instead of into a fan. A row of
/// houses is straight, so a curved street is built as a few straight rows set
/// at slight angles to one another — which is exactly what a curved Altstadt
/// street is. Let the sag grow and the row starts leaving the pavement; hold it
/// too tight and every house is its own terrace again, which is the bug.
const CHORD_SAG: f32 = 1.2;

/// How finely the marcher looks for the end of a terrace, and how far it steps
/// on when it cannot open one here.
const CHORD_STEP: f32 = 4.0;

/// How sharply a street may turn and still be the same street.
///
/// Past this the two arms are built as separate runs even though nothing else
/// arrives at the node, because a terrace cannot turn a corner and pretending
/// otherwise puts a ninety-metre straight row across the inside of a bend.
const RUN_BREAK: f32 = 0.61; // 35 degrees

/// How much wider one arm may be than the last and still be the same street.
const RUN_WIDTH_STEP: f32 = 3.0;

/// How close two rows may come before they are the same building.
const CLEARANCE_GAP: f32 = 0.5;

/// One street, followed as far as it goes.
///
/// This is the unit a town is composed of, and the one this module used not to
/// have. Everything used to be built per *polyline segment, per side*: on the
/// committed Landshut that is about five thousand independent one-house rows,
/// each deriving its own yaw from its own segment's normal. Consecutive houses
/// on the same street came out a median of four degrees apart and often twenty,
/// which is precisely the "everything stands crosswise" the town read as. Six
/// runs in ten were a single building long, and a third of the edges built
/// nothing at all because nine metres of junction clearance was taken off both
/// ends of a thirteen-metre segment.
///
/// A run is a maximal chain of edges joined through nodes where nothing else
/// arrives, broken where the street turns sharply, changes width or changes
/// surface — because those are the places a street wall really does stop.
struct Run {
    /// The polyline, in order.
    points: Vec<Vec2>,
    /// Arc length from the start to each point. One longer than `edges`.
    reach: Vec<f32>,
    /// Which edge each segment came from.
    edges: Vec<super::roadgraph::EdgeId>,
    /// Half the widest carriageway in the run, plus a pavement: the building
    /// line, held constant so a row does not step where the street widens.
    line: f32,
    /// Whether any of it is an arterial.
    arterial: bool,
    /// The nodes at the two ends, for the junction clearance.
    ends: (super::roadgraph::NodeId, super::roadgraph::NodeId),
}

/// One straight row of houses waiting to be built.
struct Terrace {
    /// Where it starts, on the building line's own axis.
    at: Vec2,
    /// The direction it runs in: the chord of the piece of street it covers.
    axis: Vec2,
    /// How long that chord is.
    span: f32,
    /// The building line for this row.
    line: f32,
    arterial: bool,
}

impl Run {
    fn total(&self) -> f32 {
        self.reach.last().copied().unwrap_or(0.0)
    }

    /// How much of one end has to be kept clear of the crossing there.
    fn clearance(&self, layout: &CityLayout, at_start: bool) -> f32 {
        let node = if at_start { self.ends.0 } else { self.ends.1 };
        if layout.graph.node(node).edges.len() >= 3 {
            JUNCTION_CLEAR
        } else {
            BEND_CLEAR
        }
    }

    /// The point `along` metres down the run, the direction there, which edge
    /// it belongs to, how far along that edge it is, and the building line.
    fn at(&self, along: f32) -> Option<(Vec2, Vec2, super::roadgraph::EdgeId, f32, f32)> {
        let along = along.clamp(0.0, self.total());
        let index = match self.reach.binary_search_by(|r| r.total_cmp(&along)) {
            Ok(i) => i.min(self.edges.len().saturating_sub(1)),
            Err(i) => i.saturating_sub(1).min(self.edges.len().saturating_sub(1)),
        };
        let (a, b) = (*self.points.get(index)?, *self.points.get(index + 1)?);
        let axis = Dir2::new(b - a).ok()?;
        let into = along - self.reach[index];
        Some((a + *axis * into, *axis, self.edges[index], into, self.line))
    }

    /// The longest straight row that can be opened at `from` without the street
    /// wandering out from under it.
    ///
    /// Grown a step at a time rather than solved, because the test is a maximum
    /// over the covered points and there is no closed form for it. The step is
    /// four metres, which on a Landshut street is a good deal finer than a
    /// house.
    fn terrace(&self, from: f32, until: f32) -> Option<Terrace> {
        let (at, _, _, _, line) = self.at(from)?;
        let mut span = 0.0f32;
        let mut axis = Vec2::X;
        let mut reach = (from + CHORD_STEP).min(until);
        while reach > from {
            let Some((end, _, _, _, _)) = self.at(reach) else {
                break;
            };
            let Ok(chord) = Dir2::new(end - at) else {
                break;
            };
            if self.sag(from, reach, at, *chord) > CHORD_SAG {
                break;
            }
            span = at.distance(end);
            axis = *chord;
            if reach >= until || reach - from >= TERRACE_MAX {
                break;
            }
            reach = (reach + CHORD_STEP).min(until);
        }
        (span > 0.0).then_some(Terrace {
            at,
            axis,
            span,
            line,
            arterial: self.arterial,
        })
    }

    /// How far the street strays from a chord laid across it.
    fn sag(&self, from: f32, to: f32, at: Vec2, axis: Vec2) -> f32 {
        let across = Vec2::new(-axis.y, axis.x);
        let mut worst = 0.0f32;
        let mut along = from;
        while along < to {
            if let Some((point, _, _, _, _)) = self.at(along) {
                worst = worst.max((point - at).dot(across).abs());
            }
            along += CHORD_STEP;
        }
        worst
    }
}

/// Chains the road graph's edges into streets.
///
/// Deterministic without drawing anything: edges are visited in `EdgeId` order
/// and each chain is extended greedily, so the same graph always gives the same
/// runs. It has to be — this decides where every house in the town stands.
fn runs(layout: &CityLayout) -> Vec<Run> {
    let graph = &layout.graph;
    let mut seen = vec![false; graph.edge_count()];
    let mut out = Vec::new();

    // The one edge that carries on from `edge` at `node`, if the street does.
    let carries_on = |edge_id: super::roadgraph::EdgeId, node: super::roadgraph::NodeId| {
        let node_ref = graph.node(node);
        if node_ref.edges.len() != 2 {
            return None;
        }
        let mine = graph.edge(edge_id);
        let next_id = *node_ref.edges.iter().find(|e| **e != edge_id)?;
        let next = graph.edge(next_id);
        if (next.width - mine.width).abs() > RUN_WIDTH_STEP || next.surface != mine.surface {
            return None;
        }
        // The turn between the two, measured as the angle the walker turns
        // through rather than the angle between the two arms.
        let far = |e: &super::roadgraph::RoadEdge, from: super::roadgraph::NodeId| {
            if e.a == from { e.b } else { e.a }
        };
        let before = graph.node(node).pos - graph.node(far(mine, node)).pos;
        let after = graph.node(far(next, node)).pos - graph.node(node).pos;
        let (Ok(before), Ok(after)) = (Dir2::new(before), Dir2::new(after)) else {
            return None;
        };
        (before.dot(*after) > RUN_BREAK.cos()).then_some((next_id, far(next, node)))
    };

    for start in 0..graph.edge_count() {
        if seen[start] {
            continue;
        }
        let start_id = super::roadgraph::EdgeId(start as u32);
        seen[start] = true;
        let edge = graph.edge(start_id);
        let mut chain = std::collections::VecDeque::from([start_id]);
        let mut nodes = std::collections::VecDeque::from([edge.a, edge.b]);

        // Forwards, then backwards, from the two ends of the seed edge.
        for forward in [true, false] {
            loop {
                let (tip_edge, tip_node) = if forward {
                    (*chain.back().unwrap(), *nodes.back().unwrap())
                } else {
                    (*chain.front().unwrap(), *nodes.front().unwrap())
                };
                let Some((next_id, beyond)) = carries_on(tip_edge, tip_node) else {
                    break;
                };
                if seen[next_id.0 as usize] {
                    break;
                }
                seen[next_id.0 as usize] = true;
                if forward {
                    chain.push_back(next_id);
                    nodes.push_back(beyond);
                } else {
                    chain.push_front(next_id);
                    nodes.push_front(beyond);
                }
            }
        }

        let nodes: Vec<_> = nodes.into();
        let edges: Vec<_> = chain.into();
        let points: Vec<Vec2> = nodes.iter().map(|n| graph.node(*n).pos).collect();
        let mut reach = Vec::with_capacity(points.len());
        let mut running = 0.0;
        reach.push(0.0);
        for pair in points.windows(2) {
            running += pair[0].distance(pair[1]);
            reach.push(running);
        }
        let widest = edges
            .iter()
            .map(|e| graph.edge(*e).width)
            .fold(0.0f32, f32::max);
        out.push(Run {
            line: widest * 0.5 + SIDEWALK_WIDTH,
            arterial: edges.iter().any(|e| graph.edge(*e).arterial),
            ends: (nodes[0], *nodes.last().unwrap()),
            points,
            reach,
            edges,
        });
    }
    out
}

/// The streets as the marcher walks them: each run's polyline and the edges
/// under it, in order.
///
/// `pub(crate)` for `core::survey`, which measures the street wall along a
/// street rather than along a twenty-metre segment of one — a hole in the
/// frontage runs across segment ends, and cut at every one of them the
/// longest hole in the town reads as twenty metres.
pub(crate) fn street_runs(layout: &CityLayout) -> Vec<(Vec<Vec2>, Vec<super::roadgraph::EdgeId>)> {
    runs(layout)
        .into_iter()
        .map(|run| (run.points, run.edges))
        .collect()
}

/// Is this rectangle standing in a street?
///
/// Not the one it faces — that one it is placed against on purpose — but any
/// *other* street that happens to run behind or beside it. An OSM town is full
/// of them: a lane ending a few metres off a main road, two streets meeting at
/// thirty degrees, a footway threading a block. The frontage of a plot squares
/// up to its own street and therefore sits at some arbitrary angle to every
/// other one, which is why this is a rotated-rectangle test and not a box
/// overlap.
fn in_a_road(
    roads: &HashMap<(i32, i32), Vec<(super::roadgraph::EdgeId, Oblong)>>,
    shape: &Oblong,
) -> bool {
    in_another_road(roads, shape, None, IN_THE_ROAD)
}

/// Is this pavement lying on somebody else's *carriageway*?
///
/// Two differences from [`in_a_road`], and both are the point. It knows which
/// street is its own, because a pavement is inside its own street's corridor by
/// construction. And it tests against the carriageway alone rather than against
/// the corridor: the corridor is the tarmac *and* a pavement either side, so
/// against the whole of it every pavement in the town rejects itself the moment
/// another street passes within a few metres — measured, that was 1870 of 4483,
/// which is not a fix for a striped market square, it is the holes back again.
///
/// A pavement meeting another pavement is two pavements meeting. A pavement
/// over another street's tarmac is the bug.
fn on_another_carriageway(
    roads: &HashMap<(i32, i32), Vec<(super::roadgraph::EdgeId, Oblong)>>,
    shape: &Oblong,
    ignore: super::roadgraph::EdgeId,
) -> bool {
    let cell = (
        (shape.centre.x / CELL).floor() as i32,
        (shape.centre.y / CELL).floor() as i32,
    );
    (-1..=1).any(|dx| {
        (-1..=1).any(|dz| {
            roads.get(&(cell.0 + dx, cell.1 + dz)).is_some_and(|near| {
                near.iter().any(|(id, road)| {
                    *id != ignore
                        && shape.clashes_with(
                            &Oblong {
                                centre: road.centre,
                                axis: road.axis,
                                // Back off the pavement the corridor reserves,
                                // leaving the tarmac it was measured from.
                                half: Vec2::new(road.half.x, road.half.y - SIDEWALK_WIDTH),
                            },
                            PAVED_OVER,
                        )
                })
            })
        })
    })
}

/// Is this shape standing on tarmac?
///
/// The carriageway alone, filed by every cell the shape reaches rather than the
/// nine round its middle — a building read off a map can be seventy metres long
/// and the grid is twenty.
fn on_the_carriageway(
    roads: &HashMap<(i32, i32), Vec<(super::roadgraph::EdgeId, Oblong)>>,
    shape: &Oblong,
    margin: f32,
) -> bool {
    let reach = shape.half.x.abs() + shape.half.y.abs();
    let (low, high) = (
        cell_of(shape.centre - Vec2::splat(reach)),
        cell_of(shape.centre + Vec2::splat(reach)),
    );
    for x in low.0..=high.0 {
        for z in low.1..=high.1 {
            if roads.get(&(x, z)).is_some_and(|near| {
                near.iter().any(|(_, road)| {
                    shape.clashes_with(
                        &Oblong {
                            centre: road.centre,
                            axis: road.axis,
                            half: Vec2::new(road.half.x, road.half.y - SIDEWALK_WIDTH),
                        },
                        margin,
                    )
                })
            }) {
                return true;
            }
        }
    }
    false
}

fn in_another_road(
    roads: &HashMap<(i32, i32), Vec<(super::roadgraph::EdgeId, Oblong)>>,
    shape: &Oblong,
    ignore: Option<super::roadgraph::EdgeId>,
    margin: f32,
) -> bool {
    let cell = (
        (shape.centre.x / CELL).floor() as i32,
        (shape.centre.y / CELL).floor() as i32,
    );
    (-1..=1).any(|dx| {
        (-1..=1).any(|dz| {
            roads.get(&(cell.0 + dx, cell.1 + dz)).is_some_and(|near| {
                near.iter()
                    .any(|(id, road)| Some(*id) != ignore && shape.clashes_with(road, margin))
            })
        })
    })
}

/// What gets built on a given street.
///
/// The one piece of urban logic an extract can support: shops and offices face
/// a main road, flats face a back street, and the civic kinds are left to the
/// zoning pass that already exists.
fn kind_for(rng: &mut ChaCha8Rng, district: District, arterial: bool) -> BuildingKind {
    let roll = rng.random_range(0.0..1.0);
    match (district, arterial) {
        (District::Downtown, _) if roll < 0.45 => BuildingKind::Offices,
        (District::Downtown, _) if roll < 0.62 => BuildingKind::Hotel,
        (_, true) if roll < 0.22 => BuildingKind::Supermarket,
        (_, true) if roll < 0.44 => BuildingKind::Restaurant,
        (_, true) if roll < 0.58 => BuildingKind::Offices,
        _ => BuildingKind::Apartments,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The nearest point on a rectangle, which is the whole of what a distance
    /// to a wall is made of — and the one piece of it that is easy to get
    /// wrong, because the rectangle is turned onto its own street and the
    /// point is not.
    #[test]
    fn the_nearest_point_on_a_wall_is_on_the_wall() {
        // Four metres by two, lying along +X, centred on the origin.
        let flat = Oblong {
            centre: Vec2::ZERO,
            axis: Vec2::X,
            half: Vec2::new(2.0, 1.0),
        };
        assert_eq!(flat.nearest(Vec2::new(0.0, 5.0)), Vec2::new(0.0, 1.0));
        assert_eq!(flat.nearest(Vec2::new(9.0, 0.0)), Vec2::new(2.0, 0.0));
        // A point inside is its own nearest point: there is no room there at
        // all, which is what the caller has to hear.
        assert_eq!(flat.nearest(Vec2::new(0.5, 0.2)), Vec2::new(0.5, 0.2));
        // And the same rectangle stood on end answers across the other axis.
        let upright = Oblong {
            centre: Vec2::ZERO,
            axis: Vec2::Y,
            half: Vec2::new(2.0, 1.0),
        };
        let near = upright.nearest(Vec2::new(5.0, 0.0));
        assert!(
            (near - Vec2::new(1.0, 0.0)).length() < 1.0e-5,
            "turned by a quarter and it still answered across its length: {near:?}"
        );
    }

    /// And the index over them. The grid is the part that can be wrong — a
    /// wall filed under one cell and looked for in another is a wall that is
    /// not there — so it is checked against looking at every building in the
    /// town, which is what the grid exists to avoid doing.
    #[test]
    fn the_wall_index_answers_what_a_look_at_every_building_would() {
        let city =
            super::super::citygen::generate(7, 600.0, crate::core::config::CityStyle::Generisch);
        let frontages = Frontages::build(&city);
        let every = |at: Vec2| {
            city.blocks
                .iter()
                .flat_map(|block| &block.buildings)
                .map(|building| {
                    let yaw = building.facing.unwrap_or(0.0);
                    Oblong {
                        centre: building.footprint.center(),
                        axis: Vec2::new(yaw.cos(), -yaw.sin()),
                        half: building.footprint.size() * 0.5,
                    }
                    .nearest(at)
                    .distance(at)
                })
                .fold(f32::INFINITY, f32::min)
        };
        // A ladder of probes across the whole square, kerbs and open ground
        // and the middles of blocks alike.
        let mut found = 0;
        for x in -6..=6 {
            for z in -6..=6 {
                let at = Vec2::new(x as f32 * 95.0, z as f32 * 95.0);
                let brute = every(at);
                match frontages.room(at, 8.0) {
                    Some(room) => {
                        found += 1;
                        assert!(
                            (room - brute).abs() < 1.0e-3,
                            "at {at:?} the index says {room:.3} m and the town says {brute:.3} m"
                        );
                    }
                    None => assert!(
                        brute > 8.0,
                        "at {at:?} the index found nothing and the town has a wall {brute:.3} m off"
                    ),
                }
            }
        }
        assert!(found > 20, "only {found} of 169 probes were near a wall");
        // And far outside the square there is nothing to find.
        assert!(
            frontages.room(Vec2::splat(4000.0), 5.0).is_none(),
            "a wall found in open country"
        );
    }

    /// Whatever survives of a mapped building, one part of it is the building.
    ///
    /// Parts are dropped one at a time, and the one that goes is often the
    /// first — the largest, the one the bake emitted as *the* building. What is
    /// left is its wings, and a wing is an `annex`: no door, no sign, no room
    /// behind the door, nowhere to hang the name the map gave it. Seventeen of
    /// Landshut's buildings were standing like that, which is a shop with no
    /// sign on it and a museum nobody can walk into.
    #[test]
    fn a_building_that_loses_its_largest_part_is_still_a_building() {
        let path = crate::core::assets::root().join("cities/landshut.ron");
        let town = super::super::atlas::load("landshut");
        assert!(
            town.is_some() || !path.exists(),
            "{} is on disk and does not load as an atlas",
            path.display()
        );
        let Some(town) = town else { return };

        let (layout, _) = super::super::atlas::layout(&town, 1, 1_000.0);
        let (real, _) = super::super::atlas::footprints(
            &town,
            &layout.graph,
            1,
            1_000.0,
            CityStyle::Landshuepf,
        );
        let before = real.len();
        let (blocks, _) = lots(&layout, 1, CityStyle::Landshuepf, real);
        assert!(
            before > 2_000 && blocks.len() > before,
            "{blocks:?} is not a town"
        );

        for block in &blocks {
            assert!(
                block.buildings.iter().any(|building| !building.annex),
                "a building at {:?} is all wings and no building",
                block.area.center()
            );
        }
    }

    /// A fan of arms leaving one node, sorted the way [`fans`] sorts them.
    fn fan_of(arms: &[(f32, f32)]) -> Vec<Arm> {
        let mut fan: Vec<Arm> = arms
            .iter()
            .enumerate()
            .map(|(index, &(degrees, width))| Arm {
                bearing: degrees.to_radians(),
                half: width * 0.5,
                edge: super::super::roadgraph::EdgeId(index as u32),
            })
            .collect();
        fan.sort_by(|a, b| a.bearing.total_cmp(&b.bearing));
        fan
    }

    /// The corners of the plate, in the node's own frame.
    fn plate_outline(arms: &[(f32, f32)]) -> Vec<Vec2> {
        let fan = fan_of(arms);
        let mesh = plate(&fan, Vec2::ZERO).expect("a junction of three arms is paved");
        let positions = mesh
            .attribute(Mesh::ATTRIBUTE_POSITION)
            .and_then(|values| values.as_float3())
            .expect("a plate has positions");
        // The first vertex is the middle of the fan; the rest are the outline.
        positions[1..]
            .iter()
            .map(|p| Vec2::new(p[0], p[2]))
            .collect()
    }

    /// The fault the player actually reported: cobbles on the pavement.
    ///
    /// Nine nodes in ten in a town read off a map are a bend in one street, not
    /// a junction between two — a curved OSM way arrives as a dozen segments
    /// with a node at every vertex. The square this replaced was laid at every
    /// one of them, at a median of fourteen metres a side, so the paving of the
    /// widest arm ran the whole length of every curved street and out over both
    /// verges. On the Altstadt that paving is Kopfsteinpflaster.
    #[test]
    fn a_bend_in_a_street_is_not_paved_as_a_junction() {
        // Two arms leaving nearly in line: a kink, not a crossing.
        assert!(plate(&fan_of(&[(0.0, 7.5), (172.0, 7.5)]), Vec2::ZERO).is_none());
        // And a dead end.
        assert!(plate(&fan_of(&[(0.0, 7.5)]), Vec2::ZERO).is_none());
        // Three arms is a junction and is paved.
        assert!(
            plate(
                &fan_of(&[(0.0, 7.5), (90.0, 7.5), (180.0, 7.5)]),
                Vec2::ZERO
            )
            .is_some()
        );
    }

    /// And the other half of it: whatever the plate covers, it may not stand
    /// out past the kerb lines of the streets that meet there. Past them is
    /// where the pavement is.
    #[test]
    fn no_part_of_a_junction_plate_lies_outside_the_streets_that_meet_there() {
        for arms in [
            vec![(0.0, 9.5), (90.0, 7.5), (180.0, 9.5), (270.0, 7.5)],
            vec![(0.0, 13.1), (90.0, 6.0), (180.0, 13.1)],
            vec![(10.0, 7.8), (140.0, 6.0), (255.0, 7.5)],
            vec![(0.0, 6.0), (35.0, 6.0), (200.0, 7.5)],
        ] {
            let fan = fan_of(&arms);
            let reach = arms
                .iter()
                .map(|&(_, width)| width * 0.5)
                .fold(0.0f32, f32::max);
            for corner in plate_outline(&arms) {
                // Inside at least one arm's corridor, or within the round
                // patch every corridor covers at the node itself.
                let covered = corner.length() <= reach + 0.05
                    || fan.iter().any(|arm| {
                        let direction = Vec2::from_angle(arm.bearing);
                        let across = corner.perp_dot(direction).abs();
                        corner.dot(direction) > -0.05 && across <= arm.half + 0.05
                    });
                assert!(
                    covered,
                    "{arms:?}: a plate corner at {corner} is outside every carriageway"
                );
            }
        }
    }

    /// A square crossing is paved as a square: the rectangle the two corridors
    /// share, and not a metre more.
    #[test]
    fn a_square_crossing_is_paved_as_the_square_it_is() {
        let outline = plate_outline(&[(0.0, 9.0), (90.0, 6.0), (180.0, 9.0), (270.0, 6.0)]);
        let (mut wide, mut deep) = (0.0f32, 0.0f32);
        for corner in &outline {
            wide = wide.max(corner.x.abs());
            deep = deep.max(corner.y.abs());
        }
        // The east-west street is 9 m wide, so the crossing is 9 m deep; the
        // north-south one is 6 m, so it is 6 m across.
        assert!(
            (wide * 2.0 - 6.0).abs() < 0.1 && (deep * 2.0 - 9.0).abs() < 0.1,
            "a 9m by 6m crossing came out {} by {}",
            wide * 2.0,
            deep * 2.0
        );
    }

    /// A T is the rectangle the through street makes with its arm, which the
    /// mitres alone cannot say: the two arms in line have kerb lines that never
    /// cross, so the corner between them is not a point. That is why the
    /// outline is a hull rather than the mitres in bearing order.
    #[test]
    fn a_tee_is_paved_across_its_whole_through_street() {
        let outline = plate_outline(&[(0.0, 8.0), (90.0, 5.0), (180.0, 8.0)]);
        let south = outline
            .iter()
            .map(|corner| corner.y)
            .fold(f32::INFINITY, f32::min);
        assert!(
            (south + 4.0).abs() < 0.1,
            "the far kerb of the through street is at {south}, not -4"
        );
    }

    /// The cap that stops a shallow fork asking for a plate the size of a
    /// block.
    #[test]
    fn a_shallow_fork_does_not_pave_the_town() {
        for corner in plate_outline(&[(0.0, 7.5), (8.0, 7.5), (190.0, 7.5)]) {
            assert!(
                corner.length() < 7.5 * PLATE_REACH + 8.0,
                "a fork at eight degrees paved out to {corner}"
            );
        }
    }

    /// Where two kerbs cross, at the one angle everybody agrees about.
    #[test]
    fn a_square_crossing_stops_the_pavement_at_the_kerb_it_meets() {
        // Two streets at a right angle: this pavement stops exactly where the
        // crossing carriageway starts, which is half its width out from the
        // node — whatever this street's own width happens to be.
        for mine in [3.0f32, 4.5, 7.5] {
            for theirs in [3.0f32, 4.5, 7.5] {
                let t = mitre(mine, theirs, std::f32::consts::FRAC_PI_2);
                assert!(
                    (t - theirs).abs() < 1e-4,
                    "a {mine}m/{theirs}m square corner mitred at {t}m"
                );
            }
        }
    }

    /// The half a grid never needed. Two streets meeting square give up half a
    /// carriageway; two meeting at forty degrees give up a good deal more,
    /// because "where the crossing carriageway starts", measured along *this*
    /// street, is further the shallower the crossing is. A town read off a map
    /// is mostly the second case, and this is the slab of pavement that used to
    /// be left lying in the road at every oblique corner in Landshut.
    #[test]
    fn an_oblique_corner_is_given_more_room_than_a_square_one() {
        let square = mitre(4.5, 4.5, std::f32::consts::FRAC_PI_2);
        let oblique = mitre(4.5, 4.5, (40.0f32).to_radians());
        assert!(
            oblique > square * 1.4,
            "a forty-degree corner mitred at {oblique}m against {square}m square"
        );
        // And a fork that is barely a fork asks for more pavement than any
        // street in the town is long, which is how `strips` knows to lay none.
        let grazing = mitre(4.5, 4.5, (2.0f32).to_radians());
        assert!(grazing > 200.0, "a grazing fork asked for only {grazing}m");
    }

    /// Past a right angle the mitre goes negative, and it has to.
    #[test]
    fn the_outside_of_a_bend_runs_past_its_node() {
        // A kink in one street: nearly straight on, turning a few degrees. The
        // pavement on the outside of the turn has to run *past* the node or the
        // bend shows a notch of bare road between two strips.
        let outside = mitre(4.5, 4.5, std::f32::consts::PI + 0.25);
        assert!(
            outside < 0.0,
            "the outside of a bend stopped {outside}m short"
        );
        // And the inside of the same bend stops just short of it.
        let inside = mitre(4.5, 4.5, std::f32::consts::PI - 0.25);
        assert!(
            inside > 0.0 && inside < 1.0,
            "the inside of a bend was trimmed {inside}m"
        );
    }

    /// The two halves of a joint meet, whatever the angle.
    ///
    /// This is the property the whole module rests on: the point where this
    /// pavement's kerb line is cut is the same point where the next one's is,
    /// so the band turns the corner with no overlap and no hole. Checked as
    /// geometry rather than as arithmetic — two arms are built, both mitres are
    /// taken, and the two answers have to land on the same spot.
    #[test]
    fn two_pavements_are_cut_at_the_same_point() {
        for degrees in [25.0f32, 55.0, 90.0, 120.0, 155.0] {
            let gap = degrees.to_radians();
            let (mine, theirs) = (4.5f32, 6.0f32);
            let a = Vec2::X;
            let b = Vec2::new(gap.cos(), gap.sin());
            // Mine is cut `t` along itself, offset onto its anticlockwise side;
            // theirs is cut `s` along itself, offset onto its clockwise side.
            let t = mitre(mine, theirs, gap);
            let s = mitre(theirs, mine, gap);
            let from_mine = a * t + Vec2::new(-a.y, a.x) * mine;
            let from_theirs = b * s + Vec2::new(b.y, -b.x) * theirs;
            assert!(
                from_mine.distance(from_theirs) < 1e-3,
                "at {degrees}° the two halves of the joint are at {from_mine:?} and {from_theirs:?}"
            );
        }
    }

    /// Nothing that is cut to a joint is left standing in the crossing street.
    ///
    /// The failure this replaces was not the kerb line — that one the old trim
    /// got right at a right angle — it was the *back* corner of the pavement,
    /// which at an acute corner swings a pavement's width further into the
    /// street the pavement is giving way to. Both corners are checked here, on
    /// both lines, at every angle a real junction comes in at.
    #[test]
    fn no_corner_of_a_pavement_lies_in_the_street_it_gives_way_to() {
        for degrees in [20.0f32, 35.0, 50.0, 70.0, 90.0, 110.0, 140.0, 170.0] {
            let gap = degrees.to_radians();
            let (mine, theirs) = (4.5f32, 6.0f32);
            let a = Vec2::X;
            let b = Vec2::new(gap.cos(), gap.sin());
            // The crossing street's carriageway: everything within `theirs` of
            // its centre line. Its near edge, seen from this side, is at
            // `+theirs` along the clockwise normal.
            let across = Vec2::new(b.y, -b.x);
            let kerb = mitre(mine, theirs, gap);
            let back = mitre(mine + SIDEWALK_WIDTH, theirs + SIDEWALK_WIDTH, gap);
            let normal = Vec2::new(-a.y, a.x);
            for (along, offset) in [(kerb, mine), (back, mine + SIDEWALK_WIDTH)] {
                let corner = a * along + normal * offset;
                assert!(
                    corner.dot(across) >= theirs - 1e-3,
                    "at {degrees}° a pavement corner sits {:.2}m inside a carriageway that starts at {theirs}m",
                    corner.dot(across)
                );
            }
        }
    }

    /// A building placed along a street looks at it.
    #[test]
    fn a_frontage_faces_its_own_street() {
        // The yaw has to turn a mesh's +Z back across the pavement towards the
        // carriageway, on both sides of a street running any direction. Get the
        // sign wrong and half the town has its back to the road — with its
        // doorway, its sign and its geraniums on the wall nobody can see.
        for angle in [0.0f32, 0.7, 2.4, -1.9] {
            let direction = Vec2::new(angle.sin(), angle.cos());
            let normal = Vec2::new(-direction.y, direction.x);
            for side in [-1.0f32, 1.0] {
                let yaw = (-normal.x * side).atan2(-normal.y * side);
                let looks = Vec2::new(yaw.sin(), yaw.cos());
                // The building stands on `+normal * side`, so it must look the
                // other way.
                assert!(
                    looks.dot(normal * side) < -0.999,
                    "a building on side {side} of a {angle} street looks {looks:?}"
                );
            }
        }
    }

    /// The middle of a town is denser than its edge.
    #[test]
    fn a_real_town_has_a_middle() {
        assert_eq!(
            district_at(Vec2::ZERO, 1000.0, true),
            District::Downtown,
            "the main road through the middle is not downtown"
        );
        assert_eq!(district_at(Vec2::ZERO, 1000.0, false), District::Midtown);
        assert_eq!(
            district_at(Vec2::new(900.0, 0.0), 1000.0, false),
            District::Industrial
        );
        // And a main road keeps some life in it all the way out.
        assert_ne!(
            district_at(Vec2::new(900.0, 0.0), 1000.0, true),
            District::Industrial
        );
        // Nothing is ever a park: a park has no frontage to build on, and
        // pretending a street is one would put a lawn across it.
        for radius in [0.0f32, 300.0, 600.0, 1_200.0] {
            for arterial in [false, true] {
                assert_ne!(
                    district_at(Vec2::new(radius, 0.0), 1000.0, arterial),
                    District::Park
                );
            }
        }
    }

    /// A ribbon faces the sky.
    #[test]
    fn a_road_is_not_laid_upside_down() {
        // The one thing about this mesh that fails silently and completely.
        // A quad wound the wrong way is culled, so the road is not dark or
        // striped or in the wrong place — it is simply not there, and what is
        // underneath it looks like the answer.
        let mesh = ribbon(8.0, 40.0, TILE);
        let positions = match mesh.attribute(Mesh::ATTRIBUTE_POSITION) {
            Some(bevy::render::mesh::VertexAttributeValues::Float32x3(v)) => v.clone(),
            _ => panic!("a ribbon has no positions"),
        };
        let indices: Vec<u32> = match mesh.indices() {
            Some(bevy::render::mesh::Indices::U32(i)) => i.clone(),
            _ => panic!("a ribbon has no indices"),
        };
        assert_eq!(indices.len(), 6, "a quad is two triangles");
        for triangle in indices.chunks(3) {
            let corner = |i: u32| Vec3::from_array(positions[i as usize]);
            let (a, b, c) = (
                corner(triangle[0]),
                corner(triangle[1]),
                corner(triangle[2]),
            );
            let facing = (b - a).cross(c - a);
            assert!(
                facing.y > 0.0,
                "a triangle faces {facing:?}, which is into the ground"
            );
        }
    }

    /// Two streets close together do not build into each other.
    #[test]
    fn a_clash_is_rejected_before_it_is_placed() {
        // The rule is that two middles closer than `CLEARANCE` of the sum of
        // their circumradii clash. Two 14x14m buildings share a wall at 14m
        // apart and overlap below that, and the check has to reject the
        // overlap while letting a terrace stand.
        let radius = Vec2::new(14.0, 14.0).length() * 0.5;
        let apart = (radius + radius) * CLEARANCE;
        assert!(apart < 14.0, "a terrace would be rejected as a clash");
        assert!(apart > 9.0, "two buildings could stand on the same ground");
    }

    /// Two rectangles at an angle to one another are told apart correctly.
    #[test]
    fn an_oblong_knows_what_it_is_standing_in() {
        let road = Oblong {
            centre: Vec2::ZERO,
            axis: Vec2::X,
            half: Vec2::new(50.0, 6.0),
        };
        // Squarely alongside, its front wall exactly on the kerb: this is where
        // every building in the town is put, and it must not read as a clash.
        let beside = Oblong {
            centre: Vec2::new(0.0, 6.0 + 7.0),
            axis: Vec2::X,
            half: Vec2::new(9.0, 7.0),
        };
        assert!(!beside.clashes_with(&road, IN_THE_ROAD));

        // Turned forty-five degrees on the same spot, so a corner swings into
        // the carriageway. This is the failure: a plot squared up to one street
        // and slanted across another.
        let slanted = Oblong {
            axis: Vec2::new(1.0, 1.0).normalize(),
            ..beside
        };
        assert!(
            slanted.clashes_with(&road, IN_THE_ROAD),
            "a corner in the road was not noticed"
        );

        // Well clear is well clear, whatever the angle.
        let away = Oblong {
            centre: Vec2::new(0.0, 40.0),
            ..slanted
        };
        assert!(!away.clashes_with(&road, IN_THE_ROAD));
    }

    /// Nothing is built on the tarmac of a street it does not face.
    #[test]
    fn no_house_stands_in_a_crossing_street() {
        // A T: a long road east to west, and a lane running south off the
        // middle of it. The lane's own buildings are placed square to the lane
        // and reach back towards the main road, and before the corridor test
        // the ones near the top of the lane stood in it.
        let mut graph = crate::world::roadgraph::RoadGraph::default();
        let west = graph.add_node(Vec2::new(-200.0, 0.0), (0, 0));
        let middle = graph.add_node(Vec2::new(0.0, 0.0), (0, 1));
        let east = graph.add_node(Vec2::new(200.0, 0.0), (0, 2));
        let south = graph.add_node(Vec2::new(0.0, 200.0), (0, 3));
        graph.connect(
            west,
            middle,
            14.0,
            true,
            crate::world::atlas::Surface::Asphalt,
        );
        graph.connect(middle, east, 14.0, true, crate::world::atlas::Surface::Sett);
        graph.connect(
            middle,
            south,
            7.5,
            false,
            crate::world::atlas::Surface::Asphalt,
        );

        let layout = CityLayout {
            grounds: Vec::new(),
            waters: Vec::new(),
            relief: None,
            seed: 1,
            half_extent: 400.0,
            x_streets: Vec::new(),
            z_streets: Vec::new(),
            blocks: Vec::new(),
            graph,
            canal: None,
        };
        let (blocks, holes) = lots(&layout, 1, CityStyle::Landshuepf, Vec::new());
        assert!(!blocks.is_empty(), "nothing was built at all");
        assert!(!holes.is_empty(), "a town with no gaps in its frontage");

        let roads = corridors(&layout);
        // The forecourts laid across those gaps are held to exactly the same
        // rule the houses are: a yard in the carriageway is worse than a green
        // wedge, because a green wedge does not have a kerb through it.
        for gaps in &holes.gaps {
            for gap in gaps {
                let yard = Oblong {
                    centre: gap.centre + gap.outward * (FORECOURT * 0.5),
                    // `yaw` turns +Z back across the pavement, so local +X is
                    // the way the street runs.
                    axis: Vec2::new(gap.yaw.cos(), -gap.yaw.sin()),
                    half: Vec2::new(gap.span, FORECOURT) * 0.5,
                };
                for near in roads.values() {
                    for (_, road) in near {
                        assert!(
                            !yard.clashes_with(road, IN_THE_ROAD),
                            "a forecourt at {} is standing in the road",
                            yard.centre
                        );
                    }
                }
                assert!(gap.span >= FORECOURT_MIN, "a yard narrower than a passage");
            }
        }

        for block in &blocks {
            let building = &block.buildings[0];
            let yaw = building.facing.expect("a lot faces its street");
            let plot = Oblong {
                centre: building.footprint.center(),
                // `facing` turns +Z outwards, so local +X — the frontage — is
                // the way the street runs.
                axis: Vec2::new(yaw.cos(), -yaw.sin()),
                half: building.footprint.size() * 0.5,
            };
            for near in roads.values() {
                for (_, road) in near {
                    assert!(
                        !plot.clashes_with(road, IN_THE_ROAD),
                        "a house at {} is standing in the road",
                        plot.centre
                    );
                }
            }
        }
    }

    #[test]
    fn a_gasse_is_flush_and_a_street_is_kerbed() {
        use super::super::atlas::Surface;
        let lane =
            |width: f32, arterial: bool, surface: Surface| super::super::roadgraph::RoadEdge {
                a: super::super::roadgraph::NodeId(0),
                b: super::super::roadgraph::NodeId(1),
                width,
                arterial,
                surface,
                length: 20.0,
                rules: Default::default(),
            };
        // A churchyard path off the market: no kerb.
        assert!(flush(&lane(4.0, false, Surface::Sett)));
        assert!(flush(&lane(4.0, false, Surface::Slabs)));
        // A four-metre residential street has cars parked down it and keeps
        // its kerb; so does anything arterial, whatever it is paved with; so
        // does a cobbled street wide enough to be a street.
        assert!(!flush(&lane(4.0, false, Surface::Asphalt)));
        assert!(!flush(&lane(4.0, true, Surface::Sett)));
        assert!(!flush(&lane(7.8, false, Surface::Sett)));
        // And nothing the generator builds, because it lays asphalt only.
        assert!(!flush(&lane(4.0, false, Surface::Gravel)));
    }

    #[test]
    fn the_old_town_is_mostly_gassen_and_the_rest_of_the_town_is_not() {
        // A guard on the rule rather than on one street: `flush` takes the
        // kerb off a fifth of the cobbled network, which is what an old town
        // is, and must not start taking it off the town. The failure this
        // catches is a bake that widens or repaves a class — the rule reads
        // two fields it does not own, and a change to either at the other end
        // would quietly unkerb Landshut or re-kerb the Altstadt.
        let Some(town) = crate::world::atlas::load("landshut") else {
            panic!("the committed Landshut atlas does not load");
        };
        let (layout, _) = crate::world::atlas::layout(&town, 1, 1000.0);
        let mut gasse = 0.0;
        let mut street = 0.0;
        for edge in layout.graph.edges() {
            if flush(edge) {
                gasse += edge.length;
            } else {
                street += edge.length;
            }
        }
        let share = gasse / (gasse + street);
        assert!(
            (0.05..0.25).contains(&share),
            "{:.0} m of Gasse against {:.0} m of street is {:.0}% \u{2014} the rule has moved",
            gasse,
            street,
            share * 100.0
        );
    }
}
