//! Turning what never moves into one mesh per material and corner of town.
//!
//! A downpipe is a cylinder, a sill a box, a gutter another box; a Landshüpf
//! house is some forty of them, each an entity of its own with a transform, a
//! bounding box and a place in every list Bevy walks per frame. They are
//! spawned apart because that is how a spawner thinks. Nothing afterwards needs
//! them apart: no system moves them, nobody collides with them, and the
//! materials they are painted with are few.
//!
//! So once a chunk has arrived, everything in it that is only a mesh, a material
//! and a place is copied into one mesh per material and [`cell`], and the pieces
//! are despawned. `world::doze` came first and only hides pieces that are out of
//! range; this is about the ones that are not. It turned merging down at the
//! time, because merging gives up the instancing that draws a street of
//! identical window boxes in one call — and that was right about small cells.
//! At thirty-two metres a street view needs five times the draw calls; at the
//! sizes below it needs no more than before, because most pieces share a
//! material with several *other* shapes and those never were one call.
//!
//! What may be welded is decided by what an entity does *not* carry. Every
//! system here that moves, repaints or breaks something finds it by a component
//! of the game's own — a shutter by `Shutter`, washing by `Hanging`, a bin by
//! `Breakaway` — so a piece with none of those, no collider and no family is one
//! that no system can find. A spawner that wants its thing left alone need only
//! say what the thing is.
//!
//! The chunk's pieces are still spawned one by one first, by the same thirty
//! spawners in the same order, so nothing here can reshuffle the town.

use bevy::asset::RenderAssetUsages;
use bevy::camera::visibility::{RenderLayers, VisibilityRange};
use bevy::ecs::archetype::{Archetype, ArchetypeId};
use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::mesh::skinning::SkinnedMesh;
use bevy::mesh::{MeshTag, MeshVertexAttributeId, PrimitiveTopology};
use bevy::platform::collections::HashMap;
use bevy::prelude::*;

use super::buildings::ChunkOf;

/// Largest piece worth copying, in vertices.
///
/// Past this a mesh is geometry rather than trim: worth its own bounding box,
/// and worth sharing between its instances instead of being written out for each.
const PIECE: usize = 400;

/// Largest weld, in vertices, which is what sixteen-bit indices reach.
const WELD: usize = u16::MAX as usize;

/// How many frames the pieces outlive their weld.
///
/// A new mesh has to reach the GPU before it can stand in for anything. Drawn
/// twice the two are the same triangles at the same depth, which cannot be seen;
/// drawn not at all for a frame would be a street that blinks.
const OVERLAP: u8 = 2;

/// Arrivals beyond which a whole town is being moved into, not walked through.
///
/// Walking brings in a ring of half a dozen chunks and they are welded one a
/// frame, because the frame that spawned them has already paid enough. A start
/// or a quick load brings in fifty behind a frame nobody expects to be short.
const RUSH: usize = 12;

/// Side of the square that is welded together, in metres, for a piece that is
/// drawn out to `end`.
///
/// A weld is measured from its middle, so its range has to grow by its own size
/// or the pieces at its rim would vanish early. That growth is what the short
/// ranges cannot afford and the long ones do not notice.
fn cell(end: f32) -> f32 {
    match end {
        end if end < 100.0 => 31.25,
        end if end < 250.0 => 62.5,
        end if end < 900.0 => 125.0,
        // One chunk. A chunk is how these things die, so a weld may not span two.
        _ => 250.0,
    }
}

/// Everything two pieces have to agree on to become one mesh.
#[derive(PartialEq, Eq, Hash)]
struct Seam {
    cell: IVec2,
    material: AssetId<StandardMaterial>,
    /// The range's two ends, as bits, because a float is not a key.
    range: Option<[u32; 2]>,
    casts: bool,
    receives: bool,
    /// Which attributes the vertices have, in the mesh's own (sorted) order.
    layout: Vec<MeshVertexAttributeId>,
    indexed: bool,
}

/// On what this module has made, so that it does not take it for a delivery.
///
/// A weld is a mesh, a material and a place with a chunk, which is the exact
/// description of a piece; without this every chunk went round twice.
#[derive(Component)]
struct Welded;

/// Chunks whose pieces are waiting, and pieces waiting to be taken away.
#[derive(Resource, Default)]
struct Bench {
    waiting: HashMap<IVec2, Vec<Entity>>,
    /// Which chunk came first, so nothing waits for ever.
    order: std::collections::VecDeque<IVec2>,
    spent: Vec<(u8, Vec<Entity>)>,
    /// Whether an archetype is made of nothing but engine. Archetypes never
    /// change what they are, so each is asked once.
    plain: HashMap<ArchetypeId, bool>,
    pieces: usize,
    welds: usize,
    /// The longest one frame has spent welding, in milliseconds. The one cost
    /// this has that a still picture of the frame time cannot show.
    worst: f32,
}

pub struct WeldPlugin;

impl Plugin for WeldPlugin {
    fn build(&self, app: &mut App) {
        // The A/B, for the same reason `--no-doze` is one.
        if std::env::args().any(|arg| arg == "--no-weld") {
            return;
        }
        app.init_resource::<Bench>().add_systems(
            Update,
            // Welding before gathering: a piece is welded in the frame after it
            // was first seen, so whoever watches for `Added` has seen it too.
            (weld.run_if(has_work), gather)
                .chain()
                .before(super::streaming::update_streaming),
        );
    }
}

/// `weld` has the world to itself while it runs, so it does not run for nothing.
fn has_work(bench: Res<Bench>) -> bool {
    !bench.order.is_empty() || !bench.spent.is_empty()
}

/// Notes what the streamer has spawned.
fn gather(
    mut bench: ResMut<Bench>,
    fresh: Query<
        (Entity, &ChunkOf),
        (
            Added<ChunkOf>,
            With<Mesh3d>,
            With<MeshMaterial3d<StandardMaterial>>,
            // Alone, or its place is somebody else's to decide.
            Without<ChildOf>,
            Without<Children>,
            Without<Welded>,
        ),
    >,
) {
    let bench = bench.bypass_change_detection();
    for (entity, ChunkOf(chunk)) in &fresh {
        bench
            .waiting
            .entry(*chunk)
            .or_insert_with(|| {
                bench.order.push_back(*chunk);
                Vec::new()
            })
            .push(entity);
    }
}

/// Whether an archetype carries nothing the game itself put there.
///
/// By crate rather than by a list: the engine hangs a dozen components of its
/// own on anything with a mesh and changes which with every release, and a list
/// that fell behind would quietly weld nothing.
fn is_plain(world: &World, archetype: &Archetype) -> bool {
    let components = world.components();
    let chunk = components.component_id::<ChunkOf>();
    let special = [
        components.component_id::<RenderLayers>(),
        components.component_id::<MeshTag>(),
        components.component_id::<SkinnedMesh>(),
    ];
    archetype.components().iter().all(|id| {
        Some(*id) == chunk
            || (!special.contains(&Some(*id))
                && components
                    .get_info(*id)
                    .is_some_and(|info| info.name().to_string().starts_with("bevy_")))
    })
}

/// Welds what is waiting, and clears away what an earlier weld replaced.
fn weld(world: &mut World) {
    world.resource_scope(|world, mut bench: Mut<Bench>| {
        let bench = bench.bypass_change_detection();
        for (frames, _) in &mut bench.spent {
            *frames -= 1;
        }
        while bench.spent.first().is_some_and(|(frames, _)| *frames == 0) {
            for piece in bench.spent.remove(0).1 {
                // Its chunk may have left in the meantime and taken it along.
                if let Ok(piece) = world.get_entity_mut(piece) {
                    piece.despawn();
                }
            }
        }

        let due = match bench.order.len() {
            0 => return,
            waiting if waiting > RUSH => waiting,
            _ => 1,
        };
        let started = std::time::Instant::now();
        for chunk in bench.order.drain(..due) {
            let pieces = bench.waiting.remove(&chunk).unwrap_or_default();
            let spent = world.resource_scope(|world, mut meshes: Mut<Assets<Mesh>>| {
                weld_chunk(world, &mut meshes, &mut bench.plain, chunk, &pieces)
            });
            bench.pieces += spent.pieces.len();
            bench.welds += spent.welds;
            if !spent.pieces.is_empty() {
                bench.spent.push((OVERLAP, spent.pieces));
            }
        }
        bench.worst = bench.worst.max(started.elapsed().as_secs_f32() * 1000.0);
        if bench.order.is_empty() {
            info!(
                "weld: {} pieces of the town so far have become {} meshes, worst frame {:.1} ms",
                bench.pieces, bench.welds, bench.worst
            );
            // The next line is about the next arrivals, not about the start.
            bench.worst = 0.0;
        }
    });
}

#[derive(Default)]
struct Spent {
    pieces: Vec<Entity>,
    welds: usize,
}

fn weld_chunk(
    world: &mut World,
    meshes: &mut Assets<Mesh>,
    plain: &mut HashMap<ArchetypeId, bool>,
    chunk: IVec2,
    pieces: &[Entity],
) -> Spent {
    let mut seams: HashMap<Seam, Vec<(Entity, Transform, AssetId<Mesh>, usize)>> =
        HashMap::default();
    // A mesh is asked about once and not once per window box.
    let mut shapes: HashMap<AssetId<Mesh>, Option<(Vec<MeshVertexAttributeId>, bool, usize)>> =
        HashMap::default();
    let materials = world.resource::<Assets<StandardMaterial>>();

    for &entity in pieces {
        let Ok(piece) = world.get_entity(entity) else {
            continue;
        };
        let archetype = piece.archetype();
        if !*plain
            .entry(archetype.id())
            .or_insert_with(|| is_plain(world, archetype))
        {
            continue;
        }
        let (Some(mesh), Some(material), Some(at)) = (
            piece.get::<Mesh3d>(),
            piece.get::<MeshMaterial3d<StandardMaterial>>(),
            piece.get::<Transform>(),
        ) else {
            continue;
        };
        if piece.get::<Visibility>() != Some(&Visibility::Inherited) {
            continue;
        }
        // Glass is sorted back to front by entity, so a pane welded to one across
        // the street could only be drawn wrongly.
        if !materials.get(&material.0).is_some_and(|material| {
            matches!(material.alpha_mode, AlphaMode::Opaque | AlphaMode::Mask(_))
        }) {
            continue;
        }
        // Mirrored, the copied triangles would face the other way.
        if at.scale.min_element() <= 0.0 {
            continue;
        }
        let range = piece.get::<VisibilityRange>();
        // Half of a crossfade has to stay exactly where its other half is.
        if range.is_some_and(|range| range.start_margin.end > 0.0 || range.use_aabb) {
            continue;
        }
        let Some((layout, indexed, vertices)) = shapes
            .entry(mesh.0.id())
            .or_insert_with(|| meshes.get(&mesh.0).and_then(shape))
        else {
            continue;
        };
        let end = range.map_or(f32::INFINITY, |range| range.end_margin.end);
        let seam = Seam {
            cell: (at.translation.xz() / cell(end)).floor().as_ivec2(),
            material: material.0.id(),
            range: range.map(|range| {
                [
                    range.end_margin.start.to_bits(),
                    range.end_margin.end.to_bits(),
                ]
            }),
            casts: !piece.contains::<NotShadowCaster>(),
            receives: !piece.contains::<NotShadowReceiver>(),
            layout: layout.clone(),
            indexed: *indexed,
        };
        seams
            .entry(seam)
            .or_default()
            .push((entity, *at, mesh.0.id(), *vertices));
    }

    let mut spent = Spent::default();
    for (seam, members) in seams {
        let mut rest = members.as_slice();
        while !rest.is_empty() {
            let mut vertices = 0;
            let fits = rest
                .iter()
                .take_while(|(_, _, _, count)| {
                    vertices += count;
                    vertices <= WELD
                })
                .count();
            let (batch, later) = rest.split_at(fits.max(1));
            rest = later;
            // One piece on its own is already one mesh.
            if batch.len() < 2 {
                continue;
            }
            let Some((mesh, middle, radius)) = join(meshes, batch) else {
                continue;
            };
            let material = world
                .get::<MeshMaterial3d<StandardMaterial>>(batch[0].0)
                .expect("asked for above")
                .clone();
            let mesh = meshes.add(mesh);
            let mut weld = world.spawn((
                Name::new("Weld"),
                Welded,
                Mesh3d(mesh),
                material,
                Transform::from_translation(middle),
                ChunkOf(chunk),
            ));
            if let Some([start, end]) = seam.range {
                // Outwards by its own size: a piece may stay a little longer than
                // it used to, and never goes sooner.
                weld.insert(VisibilityRange {
                    start_margin: 0.0..0.0,
                    end_margin: f32::from_bits(start) + radius..f32::from_bits(end) + radius,
                    use_aabb: false,
                });
            }
            if !seam.casts {
                weld.insert(NotShadowCaster);
            }
            if !seam.receives {
                weld.insert(NotShadowReceiver);
            }
            spent.welds += 1;
            spent
                .pieces
                .extend(batch.iter().map(|(entity, ..)| *entity));
        }
    }
    spent
}

/// What a mesh would need of its neighbours, or `None` if it is not for welding.
fn shape(mesh: &Mesh) -> Option<(Vec<MeshVertexAttributeId>, bool, usize)> {
    // Asked first, because everything below panics on a mesh whose vertices have
    // already been handed to the GPU — the roofs and road ribbons are, and they
    // only show up here from the second chunk on.
    let attributes = mesh.try_attributes().ok()?;
    if mesh.primitive_topology() != PrimitiveTopology::TriangleList || mesh.has_morph_targets() {
        return None;
    }
    let layout: Vec<_> = attributes.map(|(attribute, _)| attribute.id).collect();
    let vertices = mesh.count_vertices();
    (vertices <= PIECE && layout.contains(&Mesh::ATTRIBUTE_POSITION.id)).then_some((
        layout,
        mesh.indices().is_some(),
        vertices,
    ))
}

/// The pieces as one mesh, where its middle is and how far out they reach.
fn join(
    meshes: &Assets<Mesh>,
    batch: &[(Entity, Transform, AssetId<Mesh>, usize)],
) -> Option<(Mesh, Vec3, f32)> {
    // The middle of the *origins*, which is what a range is measured to. And
    // vertices are kept relative to it: written out in world coordinates they
    // would have a tenth of a millimetre left at the edge of town, which is what
    // `world::layer` lays the pavement in.
    let (min, max) = batch
        .iter()
        .fold((Vec3::MAX, Vec3::MIN), |(min, max), (_, at, ..)| {
            (min.min(at.translation), max.max(at.translation))
        });
    let middle = (min + max) * 0.5;
    let mut whole: Option<Mesh> = None;
    let mut radius = 0.0_f32;
    for (_, at, mesh, _) in batch {
        let mut at = *at;
        at.translation -= middle;
        radius = radius.max(at.translation.length());
        let piece = meshes.get(*mesh)?.clone().transformed_by(at);
        match &mut whole {
            Some(whole) => whole.merge(&piece).ok()?,
            None => whole = Some(piece),
        }
    }
    let mut whole = whole?;
    // Nobody on this side reads it again, and a town of them is worth freeing.
    whole.asset_usage = RenderAssetUsages::RENDER_WORLD;
    Some((whole, middle, radius))
}

#[cfg(test)]
mod tests {
    use super::*;
    use avian3d::prelude::Collider;

    #[derive(Component)]
    struct Marked;

    struct Bench2 {
        app: App,
        mesh: Handle<Mesh>,
        paint: Handle<StandardMaterial>,
    }

    fn workshop() -> Bench2 {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(Assets::<Mesh>::default())
            .insert_resource(Assets::<StandardMaterial>::default())
            .init_resource::<Bench>()
            .add_systems(Update, (weld, gather).chain());
        // The renderer does this in the game. Without it nothing here is ever
        // welded, and every test that expects to be left alone passes for it.
        app.register_required_components::<Mesh3d, Visibility>();
        let mesh = app
            .world_mut()
            .resource_mut::<Assets<Mesh>>()
            .add(Cuboid::new(1.0, 1.0, 1.0));
        let paint = app
            .world_mut()
            .resource_mut::<Assets<StandardMaterial>>()
            .add(StandardMaterial::default());
        Bench2 { app, mesh, paint }
    }

    impl Bench2 {
        fn piece(&self, x: f32) -> impl Bundle + use<> {
            (
                ChunkOf(IVec2::ZERO),
                Mesh3d(self.mesh.clone()),
                MeshMaterial3d(self.paint.clone()),
                Transform::from_xyz(x, 2.0, 3.0),
            )
        }

        fn settle(&mut self) {
            for _ in 0..6 {
                self.app.update();
            }
        }

        fn names(&mut self) -> usize {
            self.app
                .world_mut()
                .query_filtered::<(), With<Name>>()
                .iter(self.app.world())
                .count()
        }
    }

    fn range(end: f32) -> VisibilityRange {
        VisibilityRange {
            start_margin: 0.0..0.0,
            end_margin: end..end,
            use_aabb: false,
        }
    }

    #[test]
    fn two_sills_become_one_mesh_where_they_stood() {
        let mut shop = workshop();
        let (a, b) = (shop.piece(10.0), shop.piece(20.0));
        let a = shop.app.world_mut().spawn((a, range(400.0))).id();
        let b = shop.app.world_mut().spawn((b, range(400.0))).id();
        shop.settle();
        assert!(shop.app.world().get_entity(a).is_err());
        assert!(shop.app.world().get_entity(b).is_err());

        let world = shop.app.world_mut();
        let (mesh, at, range) = world
            .query_filtered::<(&Mesh3d, &Transform, &VisibilityRange), With<Name>>()
            .single(world)
            .unwrap();
        assert_eq!(at.translation, Vec3::new(15.0, 2.0, 3.0));
        // Whoever stood where a sill went out of sight still sees it there.
        assert_eq!(range.end_margin.end, 405.0);
        let mesh = world.resource::<Assets<Mesh>>().get(&mesh.0).unwrap();
        assert_eq!(mesh.count_vertices(), 48);
        let (min, max) = mesh
            .attribute(Mesh::ATTRIBUTE_POSITION)
            .and_then(|values| values.as_float3())
            .unwrap()
            .iter()
            .fold((f32::MAX, f32::MIN), |(min, max), at| {
                (min.min(at[0]), max.max(at[0]))
            });
        assert_eq!((min, max), (-5.5, 5.5));
    }

    /// A weld looks exactly like a piece, and once went round again as one.
    #[test]
    fn a_weld_is_not_taken_for_a_piece() {
        let mut shop = workshop();
        for x in [10.0, 20.0] {
            let piece = shop.piece(x);
            shop.app.world_mut().spawn(piece);
        }
        shop.app.update();
        shop.app.update();
        assert_eq!(shop.names(), 1);
        assert!(shop.app.world().resource::<Bench>().order.is_empty());
    }

    /// The pieces may only go once there has been a frame with the weld in it.
    #[test]
    fn a_street_does_not_blink_while_it_is_welded() {
        let mut shop = workshop();
        let (a, b) = (shop.piece(10.0), shop.piece(20.0));
        let a = shop.app.world_mut().spawn(a).id();
        shop.app.world_mut().spawn(b);
        let mut together = 0;
        for _ in 0..6 {
            shop.app.update();
            let there = shop.app.world().get_entity(a).is_ok();
            let welded = shop.names() == 1;
            assert!(there || welded, "neither the piece nor its weld is there");
            together += (there && welded) as u32;
        }
        assert_eq!(together, OVERLAP as u32);
    }

    /// The whole safety argument: anything a system could be looking for stays.
    #[test]
    fn whatever_the_game_has_marked_is_left_alone() {
        let mut shop = workshop();
        let mut kept = Vec::new();
        for x in [10.0, 12.0] {
            let piece = shop.piece(x);
            kept.push(shop.app.world_mut().spawn((piece, Marked)).id());
            let piece = shop.piece(x);
            let solid = (piece, Collider::cuboid(1.0, 1.0, 1.0));
            kept.push(shop.app.world_mut().spawn(solid).id());
            let piece = shop.piece(x);
            let child = shop.app.world_mut().spawn(piece).id();
            shop.app
                .world_mut()
                .spawn((ChunkOf(IVec2::ZERO), Transform::default(), Marked))
                .add_child(child);
            kept.push(child);
            let piece = shop.piece(x);
            kept.push(
                shop.app
                    .world_mut()
                    .spawn((piece, RenderLayers::layer(3)))
                    .id(),
            );
        }
        shop.settle();
        assert_eq!(shop.names(), 0);
        for entity in kept {
            assert!(shop.app.world().get_entity(entity).is_ok());
        }
    }

    #[test]
    fn what_is_drawn_differently_is_not_welded_together() {
        let mut shop = workshop();
        let near = (shop.piece(10.0), range(60.0));
        let far = (shop.piece(10.0), range(400.0));
        let lit = (shop.piece(10.0), NotShadowCaster);
        let away = (shop.piece(10.0), ());
        shop.app.world_mut().spawn(near);
        shop.app.world_mut().spawn(far);
        shop.app.world_mut().spawn(lit);
        shop.app.world_mut().spawn(away);
        shop.settle();
        assert_eq!(shop.names(), 0);
    }

    /// A mesh the renderer has taken has no vertices here, and says so by panicking.
    #[test]
    fn a_mesh_that_is_already_on_the_gpu_is_left_alone() {
        let mut shop = workshop();
        let mut gone = Mesh::from(Cuboid::new(1.0, 1.0, 1.0));
        gone.asset_usage = RenderAssetUsages::RENDER_WORLD;
        gone.take_gpu_data().unwrap();
        shop.mesh = shop
            .app
            .world_mut()
            .resource_mut::<Assets<Mesh>>()
            .add(gone);
        for x in [10.0, 12.0] {
            let piece = shop.piece(x);
            shop.app.world_mut().spawn(piece);
        }
        shop.settle();
        assert_eq!(shop.names(), 0);
    }

    /// Two chunks leave at different times, so they may not share a mesh.
    #[test]
    fn a_weld_never_spans_two_chunks() {
        let mut shop = workshop();
        for chunk in [IVec2::ZERO, IVec2::X] {
            for x in [248.0, 249.0] {
                let piece = shop.piece(x);
                let id = shop.app.world_mut().spawn(piece).id();
                shop.app.world_mut().entity_mut(id).insert(ChunkOf(chunk));
            }
        }
        shop.settle();
        assert_eq!(shop.names(), 2);
    }

    #[test]
    fn the_near_things_grow_least() {
        // Half a cell's diagonal is what a range can grow by.
        for end in [30.0, 99.0, 100.0, 249.0, 250.0, 899.0] {
            let growth = cell(end) * std::f32::consts::FRAC_1_SQRT_2;
            assert!(growth < 90.0, "{end} m grew by {growth} m");
        }
    }
}
