//! Chunk streaming.
//!
//! Note what is and is not streamed: the *layout* (streets, blocks, road graph)
//! is generated once and kept whole, because it is only a few thousand
//! rectangles and because traffic, pursuit and the minimap all need to query
//! parts of the city the player cannot currently see. Only the *entities* —
//! meshes and colliders — come and go with camera distance.

use bevy::platform::collections::{HashMap, HashSet};
use bevy::prelude::*;
use rand::RngExt;

use super::City;
use super::buildings::{ChunkOf, CityAssets, spawn_block};
use super::markings::{MarkingAssets, spawn_edge};
use super::props::PropAssets;
use super::roadgraph::{EdgeId, NodeId};
use crate::core::config::GameConfig;

pub const CHUNK_SIZE: f32 = 250.0;

/// Chunk containing a world-space XZ position.
pub fn chunk_of(pos: Vec2) -> IVec2 {
    IVec2::new(
        (pos.x / CHUNK_SIZE).floor() as i32,
        (pos.y / CHUNK_SIZE).floor() as i32,
    )
}

pub fn chunk_center(chunk: IVec2) -> Vec2 {
    Vec2::new(
        (chunk.x as f32 + 0.5) * CHUNK_SIZE,
        (chunk.y as f32 + 0.5) * CHUNK_SIZE,
    )
}

/// Which blocks live in which chunk. Built once from the layout.
#[derive(Resource, Default)]
pub struct ChunkIndex {
    blocks: HashMap<IVec2, Vec<usize>>,
    /// Streets, filed by the chunk their midpoint falls in. A street can span
    /// two chunks; filing it by its middle means it is painted exactly once,
    /// and the half that hangs over the edge is a few metres of line beyond a
    /// boundary nobody can see.
    streets: HashMap<IVec2, Vec<EdgeId>>,
    /// Junctions, filed by the chunk they stand in. Separate from the streets
    /// because a junction belongs to one chunk unambiguously and a street does
    /// not, and because what goes up at a junction — signals — is placed once
    /// per junction rather than once per arm.
    junctions: HashMap<IVec2, Vec<NodeId>>,
    /// Parks, woods, pitches and allotments, filed by *every* chunk their
    /// outline reaches rather than by the one their middle is in. A park is a
    /// hundred and fifty metres across and a chunk is two hundred and fifty, so
    /// filing one by its middle leaves two thirds of it bare; the planting
    /// clips itself to the chunk instead.
    grounds: HashMap<IVec2, Vec<usize>>,
}

impl ChunkIndex {
    pub fn build(city: &City) -> Self {
        let mut blocks: HashMap<IVec2, Vec<usize>> = HashMap::default();
        for (i, block) in city.blocks.iter().enumerate() {
            blocks
                .entry(chunk_of(block.area.center()))
                .or_default()
                .push(i);
        }

        let graph = &city.graph;
        let mut streets: HashMap<IVec2, Vec<EdgeId>> = HashMap::default();
        for (i, edge) in graph.edges().enumerate() {
            let middle = graph.node(edge.a).pos.midpoint(graph.node(edge.b).pos);
            streets
                .entry(chunk_of(middle))
                .or_default()
                .push(EdgeId(i as u32));
        }

        let mut junctions: HashMap<IVec2, Vec<NodeId>> = HashMap::default();
        for (id, node) in graph.nodes() {
            junctions.entry(chunk_of(node.pos)).or_default().push(id);
        }

        let mut grounds: HashMap<IVec2, Vec<usize>> = HashMap::default();
        for (i, ground) in city.grounds.iter().enumerate() {
            let (low, high) = (chunk_of(ground.bounds.min), chunk_of(ground.bounds.max));
            for x in low.x..=high.x {
                for y in low.y..=high.y {
                    grounds.entry(IVec2::new(x, y)).or_default().push(i);
                }
            }
        }

        Self {
            blocks,
            grounds,
            streets,
            junctions,
        }
    }

    pub fn chunk_count(&self) -> usize {
        self.blocks.len()
    }

    pub fn blocks_in(&self, chunk: IVec2) -> Option<&[usize]> {
        self.blocks.get(&chunk).map(|v| v.as_slice())
    }

    pub fn grounds_in(&self, chunk: IVec2) -> Option<&[usize]> {
        self.grounds.get(&chunk).map(|v| v.as_slice())
    }

    pub fn streets_in(&self, chunk: IVec2) -> Option<&[EdgeId]> {
        self.streets.get(&chunk).map(|v| v.as_slice())
    }

    pub fn junctions_in(&self, chunk: IVec2) -> Option<&[NodeId]> {
        self.junctions.get(&chunk).map(|v| v.as_slice())
    }

    /// Which chunks should be resident for a camera at `focus`.
    ///
    /// Split out from the spawn/despawn plumbing so the selection rule — the
    /// part where an off-by-one silently strands entities or pops geometry in
    /// the player's face — can be tested directly.
    pub fn desired(&self, focus: Vec2, radius: f32) -> HashSet<IVec2> {
        // Measured against chunk centres, padded by half a chunk diagonal so a
        // chunk loads as soon as any corner of it comes into range.
        let cutoff = radius + CHUNK_SIZE * std::f32::consts::SQRT_2 * 0.5;
        self.blocks
            .keys()
            .chain(self.streets.keys())
            .copied()
            .filter(|&c| chunk_center(c).distance(focus) <= cutoff)
            .collect()
    }
}

#[derive(Resource, Default)]
pub struct ActiveChunks(HashSet<IVec2>);

impl ActiveChunks {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[cfg(test)]
    pub fn only(chunk: IVec2) -> Self {
        Self(HashSet::from_iter([chunk]))
    }

    pub fn contains(&self, chunk: IVec2) -> bool {
        self.0.contains(&chunk)
    }
}

/// Throttle: streaming does not need to run every frame, and doing so would
/// scan every spawned entity 120 times a second for no benefit.
#[derive(Resource)]
pub struct StreamTimer(Timer);

impl Default for StreamTimer {
    fn default() -> Self {
        Self(Timer::from_seconds(0.25, TimerMode::Repeating))
    }
}

/// The building-side asset kits, bundled: Bevy caps a system at sixteen
/// parameters and `update_streaming` hit the ceiling the day the signs
/// arrived. Grouping the kits that only exist to be handed to
/// [`BlockContext`](crate::world::buildings::BlockContext) is the honest cut.
#[derive(bevy::ecs::system::SystemParam)]
pub struct BuildingKits<'w> {
    assets: Res<'w, CityAssets>,
    roofs: Res<'w, crate::world::rooftop::RoofKit>,
    shells: Res<'w, crate::world::shell::ShellKit>,
    signs: Res<'w, crate::world::signage::SignKit>,
    lots: Res<'w, crate::world::lots::LotKit>,
    statues: Res<'w, crate::world::statues::StatueKit>,
    stadium: Res<'w, crate::world::stadium::StadiumKit>,
    interior: Res<'w, crate::world::interior::InteriorKit>,
    frontage: Res<'w, crate::world::frontage::FrontageKit>,
    bank: Option<Res<'w, crate::audio::bank::SoundBank>>,
    // The interior staff's wardrobe and disposition tables. Optional for the
    // same reason the bank is: a chunk streamed before they land simply
    // opens its shops unstaffed, and re-entry fixes it.
    figures: Option<Res<'w, crate::ai::figure::FigureAssets>>,
    tempers: Option<Res<'w, crate::mood::feeling::Tempers>>,
}

/// The street-side kits, bundled for the same reason [`BuildingKits`] is.
///
/// Bevy caps a system at sixteen parameters, and this one went over the moment
/// the bunting arrived — which is exactly the failure the note on
/// `BuildingKits` predicted, one street's worth of new furniture later. The
/// honest cut is the same one: everything that exists only to be handed to a
/// `spawn_edge` goes in one bag.
#[derive(bevy::ecs::system::SystemParam)]
pub struct StreetKits<'w> {
    paint: Res<'w, MarkingAssets>,
    props: Res<'w, PropAssets>,
    foliage: Res<'w, crate::world::vegetation::FoliageKit>,
    wear: Res<'w, crate::world::decals::WearKit>,
    rubbish: Res<'w, crate::world::litter::LitterKit>,
    works: Res<'w, crate::world::worksite::WorksiteKit>,
    lines: Res<'w, crate::world::bunting::BuntingKit>,
    plumes: Res<'w, crate::world::plume::PlumeKit>,
    gables: Res<'w, crate::world::gable::GableKit>,
    kerbs: Res<'w, crate::world::streetside::StreetsideKit>,
    ribbons: Option<Res<'w, crate::world::streetside::Ribbons>>,
    plates: Res<'w, crate::world::streetname::StreetNameKit>,
    roadsigns: Res<'w, crate::world::roadsign::RoadSignKit>,
    signs: Res<'w, crate::world::atlas::Signposts>,
    /// The town's own monuments, and the stone they are cut from.
    monuments: Res<'w, crate::world::monument::TownMonuments>,
    pieces: Res<'w, crate::world::monument::MonumentKit>,
    /// Where the tarmac is, so nothing upright is stood on it.
    corridors: Res<'w, crate::world::streetside::Corridors>,
    frontages: Res<'w, crate::world::streetside::Frontages>,
    /// The shape of the ground, for anything planted off a street.
    terrain: Res<'w, crate::world::terrain::Terrain>,
}

pub fn update_streaming(
    mut commands: Commands,
    time: Res<Time>,
    config: Res<GameConfig>,
    city: Res<City>,
    index: Res<ChunkIndex>,
    kits: BuildingKits,
    street: StreetKits,
    mut active: ResMut<ActiveChunks>,
    mut timer: ResMut<StreamTimer>,
    cameras: Query<&GlobalTransform, With<crate::player::camera::CameraRig>>,
    // Including the ones `world::doze` has put to sleep, which every other query
    // in the game is right not to see and this one would leak.
    spawned: Query<(Entity, &ChunkOf), Allow<bevy::ecs::entity_disabling::Disabled>>,
) {
    if !timer.0.tick(time.delta()).just_finished() {
        return;
    }
    let Ok(camera) = cameras.single() else { return };

    let focus = camera.translation().xz();
    let desired = index.desired(focus, config.world.stream_radius);

    let arriving: Vec<IVec2> = desired.difference(&active.0).copied().collect();
    let ctx = crate::world::buildings::BlockContext {
        assets: &kits.assets,
        roofs: &kits.roofs,
        shells: &kits.shells,
        signs: &kits.signs,
        lots: &kits.lots,
        statues: &kits.statues,
        stadium: &kits.stadium,
        interior: &kits.interior,
        frontage: &kits.frontage,
        plumes: &street.plumes,
        gables: &street.gables,
        bank: kits.bank.as_deref(),
        cast: match (&kits.figures, &kits.tempers) {
            (Some(figures), Some(tempers)) => {
                Some(crate::world::interior::CastContext { figures, tempers })
            }
            _ => None,
        },
        seed: config.world_seed,
        lod_scale: config.graphics.lod_scale,
        style: config.city,
    };
    let foliage_range = config
        .graphics
        .lod_distance(crate::world::vegetation::RANGE);
    let wear_range = config.graphics.lod_distance(crate::world::decals::RANGE);
    let litter_range = config.graphics.lod_distance(crate::world::litter::RANGE);
    let works_range = config.graphics.lod_distance(crate::world::worksite::RANGE);
    let bunting_range = config.graphics.lod_distance(crate::world::bunting::RANGE);
    let plume_range = crate::world::plume::draw_range(config.graphics.lod_scale);
    let name_range = config
        .graphics
        .lod_distance(crate::world::streetname::RANGE)
        .min(400.0);
    let sign_range = config
        .graphics
        .lod_distance(crate::world::roadsign::RANGE)
        .min(400.0);
    let kerb_range = config
        .graphics
        .lod_distance(crate::world::streetside::RANGE)
        .min(2_000.0);
    // A town built along its streets lays its pavement along them too. A
    // generated block *is* its own pavement, so it must not have a second one
    // laid over the top.
    let streetside = city.blocks.first().is_some_and(|block| !block.paved);
    for chunk in arriving {
        // One stream per chunk and per subsystem, so a chunk's furniture is
        // identical every time it is walked back into rather than reshuffling,
        // and so planting a tree cannot move a bin.
        let mut planting = crate::core::rng::stream_for_chunk(
            config.world_seed,
            crate::core::rng::stream::VEGETATION,
            (chunk.x, chunk.y),
        );
        let mut wearing = crate::core::rng::stream_for_chunk(
            config.world_seed,
            crate::core::rng::stream::WEAR,
            (chunk.x, chunk.y),
        );

        // What the town keeps on its squares, for the handful of chunks that
        // have one. Resolved once at world build — see `world::monument` — so
        // this is a walk down a list of three, not a search.
        super::monument::spawn(&mut commands, &street.pieces, &street.monuments, chunk);

        if let Some(block_indices) = index.blocks_in(chunk) {
            for &i in block_indices {
                let block = &city.blocks[i];
                spawn_block(&mut commands, &ctx, block, chunk);
                super::vegetation::spawn_park(
                    &mut commands,
                    &street.foliage,
                    &mut planting,
                    block,
                    chunk,
                    foliage_range,
                );
            }
        }
        if let Some(grounds) = index.grounds_in(chunk) {
            let mut sowing = crate::core::rng::stream_for_chunk(
                config.world_seed,
                crate::core::rng::stream::COMMONS,
                (chunk.x, chunk.y),
            );
            for &i in grounds {
                super::vegetation::spawn_ground(
                    &mut commands,
                    &street.foliage,
                    &mut sowing,
                    &city.grounds[i],
                    &street.terrain,
                    chunk,
                    foliage_range,
                );
            }
        }
        // And the hillside, which is on no map at all — it is read off the
        // relief. Its own stream, so a wood does not reshuffle the parks.
        {
            let mut sowing = crate::core::rng::stream_for_chunk(
                config.world_seed,
                crate::core::rng::stream::WOODS,
                (chunk.x, chunk.y),
            );
            super::vegetation::spawn_hillside(
                &mut commands,
                &street.foliage,
                &mut sowing,
                &street.terrain,
                chunk,
                foliage_range,
            );
        }
        if let Some(streets) = index.streets_in(chunk) {
            let mut rng = crate::core::rng::stream_for_chunk(
                config.world_seed,
                crate::core::rng::stream::PROPS,
                (chunk.x, chunk.y),
            );
            let mut dropping = crate::core::rng::stream_for_chunk(
                config.world_seed,
                crate::core::rng::stream::LITTER,
                (chunk.x, chunk.y),
            );
            let mut digging = crate::core::rng::stream_for_chunk(
                config.world_seed,
                crate::core::rng::stream::WORKSITE,
                (chunk.x, chunk.y),
            );
            let mut stringing = crate::core::rng::stream_for_chunk(
                config.world_seed,
                crate::core::rng::stream::BUNTING,
                (chunk.x, chunk.y),
            );
            // Steam out of a gully, on the odd street. Its own draw rather than
            // one inside `decals`, because a plume is geometry and the manholes
            // are decals — they only share a hole in the ground.
            //
            // Built here rather than inside the loop, with the other four, and
            // that is a fix rather than tidying. A chunk stream is a pure
            // function of `(seed, key, chunk)`, so one constructed per edge is
            // the *same* stream every time: every street in a chunk drew the
            // same 0.09 and the same `along`, and the chunk came out with steam
            // on all of its streets or on none, each plume the same fraction of
            // the way down. One stream walked once over the edge list is what
            // the other four already do.
            let mut steaming = crate::core::rng::stream_for_chunk(
                config.world_seed,
                crate::core::rng::stream::PLUMES,
                (chunk.x, chunk.y),
            );
            for &id in streets {
                let edge = city.graph.edge(id);
                let (from, to) = (city.graph.node(edge.a).pos, city.graph.node(edge.b).pos);
                spawn_edge(
                    &mut commands,
                    &street.paint,
                    id,
                    edge,
                    from,
                    to,
                    chunk,
                    (
                        city.graph.node(edge.a).edges.len() >= 3,
                        city.graph.node(edge.b).edges.len() >= 3,
                    ),
                    street.ribbons.as_ref().and_then(|it| it.crossing(id)),
                );
                super::props::spawn_edge(
                    &mut commands,
                    &street.props,
                    &street.corridors,
                    &mut rng,
                    edge,
                    from,
                    to,
                    chunk,
                );
                super::vegetation::spawn_edge(
                    &mut commands,
                    &street.foliage,
                    &street.corridors,
                    &street.frontages,
                    &mut planting,
                    edge,
                    // Which named street this is, so a whole street is an
                    // avenue rather than four segments of one.
                    street.signs.per_edge.get(id.0 as usize).copied().flatten(),
                    from,
                    to,
                    chunk,
                    foliage_range,
                );
                super::decals::spawn_edge(
                    &mut commands,
                    &street.wear,
                    &mut wearing,
                    edge,
                    from,
                    to,
                    chunk,
                    wear_range,
                );
                super::decals::spawn_footway(
                    &mut commands,
                    &street.wear,
                    &mut wearing,
                    edge,
                    from,
                    to,
                    chunk,
                    wear_range,
                );
                super::litter::spawn_edge(
                    &mut commands,
                    &street.rubbish,
                    &mut dropping,
                    edge,
                    from,
                    to,
                    chunk,
                    litter_range,
                );
                super::worksite::spawn_edge(
                    &mut commands,
                    &street.works,
                    &mut digging,
                    edge,
                    from,
                    to,
                    chunk,
                    works_range,
                );
                if steaming.random_range(0.0..1.0) < 0.09 {
                    let along = steaming.random_range(0.2..0.8);
                    let at = from.lerp(to, along);
                    super::plume::gully(
                        &mut commands,
                        &street.plumes,
                        at,
                        chunk,
                        &plume_range,
                        &mut steaming,
                    );
                }
                if let Some(ribbons) = street.ribbons.as_deref()
                    && streetside
                {
                    // Where each of the four ends of this street's two
                    // pavements stops was worked out once, at startup, from the
                    // angles the streets actually meet at — see
                    // `streetside::mitre`. It is a fact about the network
                    // rather than about the chunk, and it was being recomputed
                    // here every time a chunk came back.
                    super::streetside::spawn_edge(
                        &mut commands,
                        &street.kerbs,
                        ribbons,
                        &kits.assets.concrete(),
                        id,
                        edge,
                        from,
                        to,
                        chunk,
                        kerb_range,
                    );
                }
                // The name on the corner, once per arm of a real junction —
                // which is where a plate actually goes, and is also what keeps
                // a curved street from wearing its own name a dozen times.
                if let Some(&Some(name)) = street.signs.per_edge.get(id.0 as usize) {
                    for (node, other) in [(edge.a, edge.b), (edge.b, edge.a)] {
                        if city.graph.node(node).edges.len() < 3 {
                            continue;
                        }
                        // The widest arm at this junction, not this one. A
                        // 7.5 m lane meeting a 13 m market street set its post
                        // back 5.75 m from the node while the crossing tarmac
                        // reached 6.55, and stood it in the road: a fifth of
                        // the town's plates were doing that.
                        let widest = city
                            .graph
                            .node(node)
                            .edges
                            .iter()
                            .map(|arm| city.graph.edge(*arm).width)
                            .fold(edge.width, f32::max);
                        super::streetname::spawn(
                            &mut commands,
                            &street.plates,
                            &street.corridors,
                            name,
                            city.graph.node(node).pos,
                            city.graph.node(other).pos,
                            edge.width,
                            widest,
                            chunk,
                            name_range,
                        );
                    }
                }
                // And the law at the mouth of it: one-way arrows, no-entry
                // discs, the boundary of the Fussgaengerzone. Once per arm
                // like the name plate, and for the same reason — what a
                // polyline calls an edge, a street calls a bend.
                for (node, other) in [(edge.a, edge.b), (edge.b, edge.a)] {
                    let Some(face) = super::roadsign::at_mouth(&city.graph, node, id) else {
                        continue;
                    };
                    let widest = city
                        .graph
                        .node(node)
                        .edges
                        .iter()
                        .map(|arm| city.graph.edge(*arm).width)
                        .fold(edge.width, f32::max);
                    super::roadsign::spawn(
                        &mut commands,
                        &street.roadsigns,
                        &street.corridors,
                        face,
                        city.graph.node(node).pos,
                        city.graph.node(other).pos,
                        edge.width,
                        widest,
                        chunk,
                        sign_range,
                    );
                }
                super::bunting::spawn_edge(
                    &mut commands,
                    &street.lines,
                    &mut stringing,
                    edge,
                    from,
                    to,
                    chunk,
                    bunting_range,
                );
            }
        }
        if let Some(junctions) = index.junctions_in(chunk) {
            for &id in junctions {
                let node = city.graph.node(id);
                // The far node as well as its position: a signal head has to
                // know which approach it faces to find its own phase in
                // `world::signals`, and a position is not a key.
                let arms: Vec<(NodeId, Vec2, f32)> = node
                    .edges
                    .iter()
                    .map(|&edge| {
                        let edge = city.graph.edge(edge);
                        let other = if edge.a == id { edge.b } else { edge.a };
                        (other, city.graph.node(other).pos, edge.width)
                    })
                    .collect();
                let arterial = node
                    .edges
                    .iter()
                    .any(|&edge| city.graph.edge(edge).arterial);
                if let Some(ribbons) = street.ribbons.as_deref()
                    && streetside
                {
                    // Read off the graph rather than off `arms`, which several
                    // other spawners share and none of them wants widened.
                    let paved = node
                        .edges
                        .iter()
                        .map(|&edge| city.graph.edge(edge))
                        .max_by(|a, b| a.width.total_cmp(&b.width))
                        .map(|edge| edge.surface)
                        .unwrap_or_default();
                    super::streetside::spawn_junction(
                        &mut commands,
                        ribbons,
                        id,
                        node.pos,
                        paved,
                        chunk,
                    );
                    // No corner pads. A junction used to be four square slabs
                    // dropped on the bisectors to fill the wedges the strips
                    // gave up, and a square on a bisector has two corners of
                    // its own to stick into two carriageways. The strips carry
                    // their corners themselves now: each is cut along the joint
                    // it shares with the next street round, so the band turns
                    // the corner and there is nothing left to fill.
                }
                super::props::spawn_junction(
                    &mut commands,
                    &street.props,
                    id,
                    node.pos,
                    &arms,
                    arterial,
                    chunk,
                );
                super::decals::spawn_junction(
                    &mut commands,
                    &street.wear,
                    &mut wearing,
                    node.pos,
                    &arms,
                    chunk,
                    wear_range,
                );
            }
        }
    }

    let leaving: HashSet<IVec2> = active.0.difference(&desired).copied().collect();
    if !leaving.is_empty() {
        for (entity, chunk) in &spawned {
            if leaving.contains(&chunk.0) {
                commands.entity(entity).despawn();
            }
        }
    }

    active.0 = desired;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::{City, citygen};

    fn index() -> (City, ChunkIndex) {
        let city = City(citygen::generate(
            0xA17E_5EED,
            1000.0,
            crate::core::config::CityStyle::Generisch,
        ));
        let index = ChunkIndex::build(&city);
        (city, index)
    }

    #[test]
    fn chunk_math_is_consistent() {
        for pos in [
            Vec2::new(0.0, 0.0),
            Vec2::new(-513.0, 742.0),
            Vec2::new(249.9, -0.1),
        ] {
            let c = chunk_of(pos);
            let center = chunk_center(c);
            assert!(
                (center - pos).abs().max_element() <= CHUNK_SIZE,
                "{pos:?} mapped to chunk {c:?} centred at {center:?}"
            );
            assert_eq!(chunk_of(center), c, "chunk centre must map back to itself");
        }
    }

    #[test]
    fn every_block_lands_in_a_chunk() {
        let (city, index) = index();
        let total: usize = index.blocks.values().map(|v| v.len()).sum();
        assert_eq!(total, city.blocks.len(), "blocks lost during indexing");
        assert!(index.chunk_count() > 10);
    }

    #[test]
    fn distant_chunks_are_not_resident() {
        let (_city, index) = index();
        let near = index.desired(Vec2::ZERO, 400.0);
        assert!(!near.is_empty(), "nothing loaded at the city centre");

        // A chunk on the far edge must not be resident from the centre.
        let far_corner = chunk_of(Vec2::new(950.0, 950.0));
        assert!(
            !near.contains(&far_corner),
            "far corner should not be resident with a 400m radius"
        );
    }

    #[test]
    fn moving_away_evicts_the_old_neighbourhood() {
        let (_city, index) = index();
        let radius = 300.0;
        let here = index.desired(Vec2::new(-800.0, -800.0), radius);
        let there = index.desired(Vec2::new(800.0, 800.0), radius);

        assert!(!here.is_empty() && !there.is_empty());
        assert!(
            here.is_disjoint(&there),
            "opposite corners of a 2km city must share no resident chunks"
        );
    }

    #[test]
    fn residency_grows_monotonically_with_radius() {
        let (_city, index) = index();
        let focus = Vec2::new(120.0, -60.0);
        let small = index.desired(focus, 300.0);
        let large = index.desired(focus, 900.0);
        assert!(
            small.is_subset(&large),
            "a larger radius must be a superset of a smaller one"
        );
        assert!(large.len() > small.len());
    }
}
