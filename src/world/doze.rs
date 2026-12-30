//! Putting the small things to sleep where nobody can see them.
//!
//! Nearly everything the streamer spawns carries a `VisibilityRange`: a window
//! box to a hundred metres, a crisp packet to forty, a wing mirror to
//! eighty-five. The range stops such a thing being *drawn*. It does not stop it
//! being *asked about*. Every frame, Bevy measures the distance from every
//! camera to every entity with a range, then walks every mesh in the world once
//! per camera, once for the sun and once more to clear up after itself — and
//! the streamer keeps nine hundred metres of town resident for the sake of its
//! rooflines. So a town of two hundred thousand meshes spent its frame being
//! told, two hundred thousand times over, that a flowerpot half a kilometre
//! away is still too far away to matter. README, "Where the frame actually
//! goes", had already found the frame to be bound by exactly this and by no
//! renderer setting at all.
//!
//! This asks the question once per *patch* of town instead. What a chunk spawns
//! is filed by where it stands and how far it is drawn; when the camera is
//! further from a whole patch than anything in it reaches, the patch gets
//! [`Disabled`], which takes it out of every query there is, and it comes back
//! a few metres before the first of it could be seen. Nothing changes in the
//! picture: an entity only ever sleeps where its own range already hid it.
//!
//! Two alternatives were turned down:
//!
//! * **Not spawning it.** A second, shorter streaming radius for detail is the
//!   textbook answer and would save the memory as well. It means splitting some
//!   thirty spawners in half along a line that runs through the middle of their
//!   random draws, and every draw in this city is load-bearing.
//! * **Merging it, per building.** It gives up the instancing that makes a street
//!   of identical window boxes one draw — which matters most on Metal, where
//!   there is no multi-draw to win it back. Merged by the *block* it needs no
//!   more draws than before, and `world::weld` does that now, a few
//!   frames after the pieces were filed here: what sleeps is mostly welds.
//!
//! What may be put to sleep is deliberately narrow. Nothing with a body or a
//! collider, because a town must stay solid whether or not it is looked at;
//! nothing hung on a body that can leave where it was filed — a cone, a bicycle
//! off its rack, a shop clerk with a grudge — or it would be asleep in the
//! player's hands; and nothing outside a chunk except a car's fittings, because
//! everything else out there moves.

use avian3d::prelude::{Collider, RigidBody};
use bevy::camera::visibility::VisibilityRange;
use bevy::ecs::entity_disabling::Disabled;
use bevy::platform::collections::HashMap;
use bevy::prelude::*;

use super::buildings::ChunkOf;
use super::mayhem::Breakaway;
use super::streaming::ActiveChunks;
use crate::player::camera::CameraRig;
use crate::vehicle::spawn::{Vehicle, fittings_range};

/// Side of one patch, in metres.
///
/// Small against the ranges being tested, or a patch is awake for its nearest
/// corner's sake over most of its area; large enough that there are thousands
/// of them to ask and not tens of thousands. About one building and its bit of
/// pavement.
const PATCH: f32 = 32.0;

/// How much nearer than its range a patch is woken, and how much further it has
/// to be before it sleeps again, in metres.
///
/// The first has to cover how far a camera travels between two looks, plus the
/// frame a woken entity needs to be measured and extracted. The gap between
/// them is what stops somebody pacing up and down on the line from waking a
/// street at every step.
const WAKE: f32 = 14.0;
const SLEEP: f32 = 26.0;

/// How far the camera moves before the question is worth asking again.
const STRIDE: f32 = 4.0;

/// The range classes patches are filed under, in metres.
///
/// Rounding *up* to one of these is what lets one distance test speak for a
/// whole patch. Anything drawn further than the last is not filed at all: it
/// reaches past the streaming radius, so it would never sleep.
const REACHES: [f32; 9] = [50.0, 75.0, 110.0, 150.0, 200.0, 280.0, 400.0, 560.0, 800.0];

/// Which class a range end belongs to, or `None` if it is not worth filing.
fn class_of(end: f32) -> Option<usize> {
    // `!(<=)` and not `>`, so a NaN is refused rather than filed.
    REACHES.iter().position(|reach| end <= *reach)
}

/// How a patch is, and the one step between.
///
/// Going to sleep takes two looks rather than one. After a teleport the things
/// left behind were on screen in the frame before, and an entity disabled in
/// that state keeps a stale "visible" in the render world; one frame in between
/// lets Bevy see for itself that they have gone.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum State {
    #[default]
    Awake,
    Drowsy,
    Asleep,
}

impl State {
    /// The next state, from how far away the camera is and how far the patch
    /// reaches.
    fn next(self, distance: f32, reach: f32) -> Self {
        if distance < reach + WAKE {
            return State::Awake;
        }
        match self {
            State::Awake if distance > reach + SLEEP => State::Drowsy,
            State::Awake => State::Awake,
            State::Drowsy | State::Asleep => State::Asleep,
        }
    }
}

/// Everything of one reach on one patch of one chunk.
struct Patch {
    /// The box the *origins* lie in, which is what a range is measured to.
    min: Vec3,
    max: Vec3,
    state: State,
    members: Vec<Entity>,
}

impl Patch {
    fn distance(&self, from: Vec3) -> f32 {
        from.distance(from.clamp(self.min, self.max))
    }
}

/// Every patch, by the chunk that owns it.
///
/// By chunk because a chunk is how these entities die: the streamer despawns
/// all of one at a time, so a chunk leaving takes its patches along.
/// `world::weld` is the exception — it takes pieces away one by one, after they
/// were filed — so a patch is combed for the dead when it turns over.
#[derive(Resource, Default)]
pub struct Patches(HashMap<IVec2, HashMap<(IVec2, usize), Patch>>);

/// On a car that is out of range: first noted, and at the next look put to sleep.
/// The same two steps a [`State`] takes and for the same reason.
#[derive(Component, Clone, Copy, PartialEq, Eq)]
pub enum Bare {
    Soon,
    Now,
}

pub struct DozePlugin;

impl Plugin for DozePlugin {
    fn build(&self, app: &mut App) {
        // The A/B. The two halves of a measurement have to come out of one
        // binary and one minute (`.claude/rules/verification.md`).
        if std::env::args().any(|arg| arg == "--no-doze") {
            return;
        }
        app.init_resource::<Patches>().add_systems(
            Update,
            // Before the streamer, so that what it spawns this frame is filed
            // in the next one — by which time it has a real `GlobalTransform`
            // and every `Added` in the game has had its look at it.
            (file, settle, settle_cars)
                .chain()
                .before(super::streaming::update_streaming),
        );
    }
}

/// Files what the streamer has spawned.
fn file(
    mut patches: ResMut<Patches>,
    fresh: Query<
        (Entity, &GlobalTransform, &VisibilityRange),
        (
            Added<VisibilityRange>,
            Without<Collider>,
            Without<RigidBody>,
        ),
    >,
    chunks: Query<&ChunkOf>,
    parents: Query<&ChildOf>,
    loose: Query<(Option<&RigidBody>, Has<Breakaway>)>,
) {
    // Whatever is not nailed down, or is only nailed down until it is hit.
    let wanders = |entity| {
        loose.get(entity).is_ok_and(|(body, breaks)| {
            breaks || body.is_some_and(|body| !matches!(body, RigidBody::Static))
        })
    };
    for (entity, at, range) in &fresh {
        let Some(class) = class_of(range.end_margin.end) else {
            continue;
        };
        let Some(ChunkOf(chunk)) = std::iter::once(entity)
            .chain(parents.iter_ancestors(entity))
            .find_map(|entity| chunks.get(entity).ok())
        else {
            continue;
        };
        if std::iter::once(entity)
            .chain(parents.iter_ancestors(entity))
            .any(wanders)
        {
            continue;
        }
        let at = at.translation();
        let cell = (at.xz() / PATCH).floor().as_ivec2();
        let patch = patches
            .0
            .entry(*chunk)
            .or_default()
            .entry((cell, class))
            .or_insert_with(|| Patch {
                min: at,
                max: at,
                state: State::Awake,
                members: Vec::new(),
            });
        patch.min = patch.min.min(at);
        patch.max = patch.max.max(at);
        // A straggler: awake, so the patch it joins has to be asked again.
        if patch.state == State::Asleep {
            patch.state = State::Drowsy;
        }
        patch.members.push(entity);
    }
}

/// Wakes and rests whole patches as the camera moves.
fn settle(
    mut commands: Commands,
    mut patches: ResMut<Patches>,
    active: Res<ActiveChunks>,
    cameras: Query<&GlobalTransform, With<CameraRig>>,
    alive: Query<(), (With<VisibilityRange>, Allow<Disabled>)>,
    mut stood: Local<Option<Vec3>>,
    mut pending: Local<bool>,
) {
    let Ok(camera) = cameras.single() else { return };
    let from = camera.translation();
    let still = stood.is_some_and(|stood| stood.distance_squared(from) < STRIDE * STRIDE);
    if still && !*pending && !patches.is_changed() {
        return;
    }
    *stood = Some(from);
    *pending = false;

    // Read past the change detection: this system moving its own patches along
    // is not news to it.
    let patches = patches.bypass_change_detection();
    if patches.0.keys().any(|chunk| !active.contains(*chunk)) {
        patches.0.retain(|chunk, _| active.contains(*chunk));
    }

    let (mut waking, mut resting) = (Vec::new(), Vec::new());
    for (&(_, class), patch) in patches.0.values_mut().flatten() {
        let was = patch.state;
        patch.state = was.next(patch.distance(from), REACHES[class]);
        if was != patch.state {
            patch.members.retain(|member| alive.contains(*member));
        }
        match (was, patch.state) {
            // From drowsy too: a straggler makes a sleeping patch drowsy, and
            // what was in it before is still asleep.
            (State::Drowsy | State::Asleep, State::Awake) => {
                waking.extend_from_slice(&patch.members)
            }
            (State::Drowsy, State::Asleep) => resting.extend_from_slice(&patch.members),
            _ => {}
        }
        *pending |= patch.state == State::Drowsy;
    }
    turn_over(&mut commands, waking, resting);
}

/// The same for what is bolted to a car: mirrors, bumpers, seats, rims.
///
/// Eight hundred cars stand in this town and each of them is some thirty
/// pieces, all resident from the first frame to the last because a parked car is
/// not streamed. They move, so they are not filed; there are few enough of them
/// to be asked one at a time.
fn settle_cars(
    mut commands: Commands,
    cameras: Query<&GlobalTransform, With<CameraRig>>,
    cars: Query<(Entity, &GlobalTransform, Option<&Bare>), With<Vehicle>>,
    settled: Query<Entity, Added<Vehicle>>,
    family: Query<&Children, Allow<Disabled>>,
    parts: Query<(), (With<VisibilityRange>, Allow<Disabled>)>,
) {
    let Ok(camera) = cameras.single() else { return };
    let from = camera.translation();
    let reach = fittings_range().end_margin.end;

    let (mut waking, mut resting) = (Vec::new(), Vec::new());
    for (car, at, bare) in &cars {
        // A car built this frame has no lamps yet and no transform worth
        // measuring; it is asked on the next one.
        if settled.contains(car) {
            continue;
        }
        let distance = at.translation().distance(from);
        let list = match bare {
            None if distance > reach + SLEEP => {
                commands.entity(car).insert(Bare::Soon);
                continue;
            }
            Some(Bare::Soon) if distance >= reach + WAKE => {
                commands.entity(car).insert(Bare::Now);
                &mut resting
            }
            Some(_) if distance < reach + WAKE => {
                commands.entity(car).remove::<Bare>();
                &mut waking
            }
            _ => continue,
        };
        list.extend(
            family
                .iter_descendants(car)
                .filter(|part| parts.contains(*part)),
        );
    }
    turn_over(&mut commands, waking, resting);
}

/// Applies one look's worth of changes in one go.
fn turn_over(commands: &mut Commands, waking: Vec<Entity>, resting: Vec<Entity>) {
    if waking.is_empty() && resting.is_empty() {
        return;
    }
    commands.queue(move |world: &mut World| {
        // Forgiving on both sides: a bin that has been driven into, a car the
        // traffic recycled or a sill that has since been welded to its
        // neighbours may be gone by the time this is applied.
        for entity in resting {
            if let Ok(mut entity) = world.get_entity_mut(entity) {
                entity.insert(Disabled);
            }
        }
        for entity in waking {
            let Ok(mut entity) = world.get_entity_mut(entity) else {
                continue;
            };
            entity.remove::<Disabled>();
            // Propagation runs on change, and whatever this hangs from may have
            // moved or been hidden while it slept.
            if let Some(mut transform) = entity.get_mut::<Transform>() {
                transform.set_changed();
            }
            if let Some(mut visibility) = entity.get_mut::<Visibility>() {
                visibility.set_changed();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole promise: asleep only where the range had already hidden it.
    #[test]
    fn nothing_sleeps_inside_its_own_range() {
        for end in [30.0, 47.0, 95.2, 110.0, 336.0, 799.0] {
            let reach = REACHES[class_of(end).unwrap()];
            assert!(reach >= end, "{end} m was filed under {reach}");
            for state in [State::Awake, State::Drowsy, State::Asleep] {
                assert_eq!(state.next(end, reach), State::Awake);
            }
        }
    }

    #[test]
    fn what_reaches_the_horizon_is_never_filed() {
        assert_eq!(class_of(f32::INFINITY), None);
        assert_eq!(class_of(f32::NAN), None);
        assert_eq!(class_of(2_000.0), None);
    }

    #[test]
    fn pacing_on_the_line_wakes_nobody() {
        let reach = 110.0;
        let between = reach + (WAKE + SLEEP) * 0.5;
        assert_eq!(State::Awake.next(between, reach), State::Awake);
        assert_eq!(State::Asleep.next(between, reach), State::Asleep);
    }

    #[test]
    fn a_patch_takes_two_looks_to_go_to_sleep() {
        let once = State::Awake.next(1_000.0, 50.0);
        assert_eq!(once, State::Drowsy);
        assert_eq!(once.next(1_000.0, 50.0), State::Asleep);
    }

    fn range(end: f32) -> VisibilityRange {
        VisibilityRange {
            start_margin: 0.0..0.0,
            end_margin: end..end,
            use_aabb: false,
        }
    }

    /// A headless street: one chunk, a camera and the systems.
    fn street() -> (App, Entity) {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, TransformPlugin))
            .init_resource::<Patches>()
            .init_resource::<ActiveChunks>()
            .add_systems(Update, (file, settle, settle_cars).chain());
        app.world_mut()
            .insert_resource(ActiveChunks::only(IVec2::ZERO));
        let camera = app
            .world_mut()
            .spawn((CameraRig::default(), Transform::default()))
            .id();
        (app, camera)
    }

    fn look_from(app: &mut App, camera: Entity, x: f32) {
        app.world_mut()
            .get_mut::<Transform>(camera)
            .unwrap()
            .translation
            .x = x;
        // One to propagate, one to grow drowsy, one to sleep, one to apply.
        for _ in 0..4 {
            app.update();
        }
    }

    #[test]
    fn a_flowerpot_sleeps_when_you_leave_and_wakes_when_you_return() {
        let (mut app, camera) = street();
        let pot = app
            .world_mut()
            .spawn((ChunkOf(IVec2::ZERO), Transform::default(), range(40.0)))
            .id();
        let asleep = |app: &App| app.world().get::<Disabled>(pot).is_some();

        look_from(&mut app, camera, 10.0);
        assert!(!asleep(&app), "asleep at arm's length");
        look_from(&mut app, camera, 500.0);
        assert!(asleep(&app), "awake half a kilometre off");
        look_from(&mut app, camera, 10.0);
        assert!(!asleep(&app), "did not wake");
    }

    /// A town that stopped being solid out of sight would drop every car on it.
    #[test]
    fn anything_with_a_collider_stays_awake() {
        let (mut app, camera) = street();
        let wall = app
            .world_mut()
            .spawn((
                ChunkOf(IVec2::ZERO),
                Transform::default(),
                range(40.0),
                Collider::cuboid(1.0, 1.0, 1.0),
            ))
            .id();
        look_from(&mut app, camera, 500.0);
        assert!(app.world().get::<Disabled>(wall).is_none());
    }

    /// A bicycle pushed down the street is still there at the end of it.
    #[test]
    fn what_can_be_carried_off_is_never_filed() {
        for body in [RigidBody::Dynamic, RigidBody::Kinematic] {
            let (mut app, camera) = street();
            let saddle = app
                .world_mut()
                .spawn((Transform::default(), range(40.0)))
                .id();
            app.world_mut()
                .spawn((ChunkOf(IVec2::ZERO), Transform::default(), body))
                .add_child(saddle);
            look_from(&mut app, camera, 500.0);
            assert!(app.world().get::<Disabled>(saddle).is_none());
        }
    }

    /// Something joins a sleeping patch in the very frame the camera walks up.
    #[test]
    fn a_straggler_does_not_leave_the_others_asleep() {
        let (mut app, camera) = street();
        let mut pot = || {
            app.world_mut()
                .spawn((ChunkOf(IVec2::ZERO), Transform::default(), range(40.0)))
                .id()
        };
        let first = pot();
        look_from(&mut app, camera, 500.0);
        assert!(app.world().get::<Disabled>(first).is_some());

        app.world_mut()
            .spawn((ChunkOf(IVec2::ZERO), Transform::default(), range(40.0)));
        *app.world_mut().get_mut::<GlobalTransform>(camera).unwrap() =
            GlobalTransform::from_xyz(5.0, 0.0, 0.0);
        look_from(&mut app, camera, 5.0);
        assert!(app.world().get::<Disabled>(first).is_none());
    }

    /// The parts are driven off while they sleep, and wake where the car is
    /// rather than where they were left.
    #[test]
    fn a_mirror_wakes_up_on_its_car() {
        let (mut app, camera) = street();
        let mirror = app
            .world_mut()
            .spawn((Transform::default(), range(40.0)))
            .id();
        let car = app
            .world_mut()
            .spawn((Vehicle, Transform::default()))
            .add_child(mirror)
            .id();
        look_from(&mut app, camera, 500.0);
        assert!(app.world().get::<Disabled>(mirror).is_some());
        assert!(app.world().get::<Disabled>(car).is_none());

        app.world_mut()
            .get_mut::<Transform>(car)
            .unwrap()
            .translation
            .x = 505.0;
        for _ in 0..4 {
            app.update();
        }
        assert!(app.world().get::<Disabled>(mirror).is_none());
        let at = app.world().get::<GlobalTransform>(mirror).unwrap();
        assert_eq!(at.translation().x, 505.0);
    }

    /// The streamer despawns a chunk by query, and a query does not see the
    /// sleeping unless it is told to.
    #[test]
    fn a_leaving_chunk_takes_its_patches_along() {
        let (mut app, camera) = street();
        app.world_mut()
            .spawn((ChunkOf(IVec2::ZERO), Transform::default(), range(40.0)));
        look_from(&mut app, camera, 500.0);
        assert_eq!(app.world().resource::<Patches>().0.len(), 1);
        app.world_mut().insert_resource(ActiveChunks::default());
        look_from(&mut app, camera, 520.0);
        assert!(app.world().resource::<Patches>().0.is_empty());
    }
}
