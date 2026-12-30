//! Day/night cycle.
//!
//! Drives the sun, sky, fog and ambient fill from a single clock. Fog colour is
//! kept locked to the sky colour on purpose: if they diverge, distant buildings
//! fade into a band that does not match the horizon and the illusion collapses.
//!
//! The clock is not the only input any more. Cloud cover comes from `weather`,
//! and what it does here is most of what makes an overcast day read as one: the
//! direct beam drops away, the skylight that replaces it climbs, the warmth goes
//! out of the sun, and the haze thickens. What the sky *itself* does is not here
//! — Bevy's atmosphere is a scattering model and has no clouds in it, so the
//! deck is `world::sky`'s, hung on the same cover value this module reads.

use std::f32::consts::PI;

use bevy::light::GlobalAmbientLight;
use bevy::pbr::{DistanceFog, FogFalloff};
use bevy::prelude::*;

use crate::core::config::GameConfig;
use crate::world::buildings::CityAssets;
use crate::world::weather::Weather;

/// How bright a lit window is at full dark, as a multiple of the frame's white
/// point.
///
/// Not nits, and the comment here said nits for a long time — "the same scale
/// the tracer and explosion flashes use". It is worth writing down exactly why
/// that is wrong, because the arithmetic that follows from it is off by four
/// orders of magnitude and the mistake is invisible until something is set to a
/// plausible-looking radiance and the whole city turns white.
///
/// In Bevy's *forward* path, emissive is scaled by `mix(1.0, view.exposure,
/// emissive.a)`, so an emissive with alpha 1 really is quoted in nits and really
/// is divided down by the aperture. This renderer is deferred at every tier —
/// see `render::RenderPlugin` — and the g-buffer has no room for that alpha:
/// `deferred_gbuffer_from_pbr_input` packs `emissive.rgb` into an RGB9E5
/// channel and `pbr_input_from_deferred_gbuffer` unpacks it as
/// `vec4(emissive, 0.0)`. Alpha zero means `mix(1.0, exposure, 0.0)` is 1.0, so
/// emissive is added to the frame *after* exposure, at face value.
///
/// Which means this number is already in the units the tonemapper works in: 1.0
/// is the white point at every hour of the day. Three is a window that clips,
/// with enough over it to carry a halo now that `render::BLOOM_THRESHOLD` gives
/// bloom something to find — and that halo is the thing that was actually
/// missing, not the brightness. It scales with `1.0 - brightness`, so at three
/// in the afternoon a window sits at a fifth of a white point and reads as a
/// pane with a room behind it, which is what it should read as.
///
/// `world::interior` is the one place that already had this right, and says so.
const WINDOW_GLOW: f32 = 3.0;

/// And what a window is lit to when it is broad daylight outside.
///
/// Against a sunlit render at about two thirds of the white point, an eighth
/// was meant to read as a room seen through glass — darker than the wall
/// around it. It did not: an eighth of `WINDOW_GLOW` is over a third of a
/// white point, *added* to a pane that is already reflecting the sky, and
/// through the mask's tungsten tint, so every window in Landshut at noon was
/// a warm yellow rectangle and every shopfront a cream board brighter than
/// the sunlit wall. A twentieth keeps the room from going black and lets the
/// glass be glass.
const DAYLIT_PANE: f32 = 0.05;

#[derive(Resource, Debug, Clone)]
pub struct TimeOfDay {
    /// Hours since midnight, 0..24.
    pub hours: f32,
    pub paused: bool,
}

/// Marks the sun so the cycle can find it.
#[derive(Component)]
pub struct Sun;

/// Marks the second directional light: the sun's light coming back up off the
/// street, from the side the sun is not on.
///
/// A separate marker rather than a second `Sun`, because everything that asks
/// for the sun means the beam: `render::shadows` builds cascades for it,
/// `render::volumetrics` puts shafts in it, and `world::sky` reasons about the
/// disc. None of that belongs to a fill. See [`BOUNCE_TILT`].
#[derive(Component)]
pub struct Bounce;

/// Unit vector from the city up towards the sun.
///
/// The one parameterisation of where the sun is. `apply_sky` points the light
/// along it, and [`sun_elevation`] is its `y` — so the grade, the fog, the
/// exposure and the shadows can never disagree with the disc the atmosphere
/// draws. They used to: the transform was built from an angle here, the rest of
/// the pipeline from `sin` of the same angle, and the constant +Z lean below
/// meant the two answers differed at every hour except sunrise and sunset.
///
/// The +Z component is a declination: the sun crosses the sky to one side of
/// overhead, peaking at about 71°, so noon shadows lean instead of vanishing
/// under their buildings — and `looking_to`'s up-vector never degenerates.
pub fn sun_direction(hours: f32) -> Dir3 {
    let angle = (hours - 6.0) / 12.0 * PI;
    Dir3::new(Vec3::new(angle.cos(), angle.sin(), 0.35))
        .expect("the declination keeps the direction away from zero")
}

/// About -0.94 at midnight, 0 at sunrise/sunset, +0.94 at noon.
///
/// Not ±1 at the extremes: this is the *geometric* `y` of [`sun_direction`],
/// declination and all, not the sine it used to be. Everything keyed to it —
/// the twilight ramps, the warmth bands — shifts by that six percent, which is
/// under four game-minutes at the horizon and buys the guarantee that the value
/// being ramped on is the elevation of the sun actually being drawn.
pub fn sun_elevation(hours: f32) -> f32 {
    sun_direction(hours).y
}

/// 0 at night, 1 in full day, with a soft ramp through twilight.
///
/// The ramp starts *below* the horizon deliberately. Sunset is not the end of
/// daylight — civil twilight is another six degrees of it, and the sky stays
/// bright through all of them. Clamping at zero elevation made the city snap
/// from lit to black over about a second of wall clock.
pub fn daylight(hours: f32) -> f32 {
    // -0.11 is roughly six degrees below the horizon; 0.25 is fifteen above.
    ((sun_elevation(hours) + 0.11) / 0.36)
        .clamp(0.0, 1.0)
        .powf(0.6)
}

/// What cloud leaves of the direct beam.
///
/// Not linear, because cloud is not: a thin veil barely dims the ground, and it
/// is the last of the cover that kills the shadows. A solid overcast passes
/// about a tenth of the sun — the rest arrives as skylight instead, which is
/// what [`skylight_gain`] puts back.
pub fn sunlight_through(cover: f32) -> f32 {
    1.0 - 0.90 * cover.clamp(0.0, 1.0).powf(1.6)
}

/// And what it puts back as skylight.
///
/// An overcast sky is not an absence of light, it is one enormous soft source.
/// Without this the city under cloud goes dark rather than flat, which is the
/// usual tell that weather was implemented as a multiplier.
pub fn skylight_gain(cover: f32) -> f32 {
    1.0 + 0.85 * cover.clamp(0.0, 1.0)
}

/// Direct sunlight at the top of the day, in lux. The camera is metered for
/// exactly this — see `render`.
const SUN_LUX: f32 = 110_000.0;

/// What fraction of the sunlight falling on a street comes back off it.
///
/// This is the one thing a directionless ambient term is genuinely the right
/// model for, and getting it wrong in both directions in turn is most of the
/// history of the lighting here. A sunlit street is lit twice: once by the sun,
/// and once by every wall and metre of pavement around it throwing a share of
/// that sun back. None of the second half is traced, so it has to be asserted.
///
/// It used to be asserted as a flat five hundred lux at every hour of the day,
/// which is wrong at both ends — far too much at dawn, and far too little at
/// noon, where it left a shadow lit by the environment map alone. That mattered
/// more than the brightness suggests, because the environment map is the *sky*,
/// and a clear sky is Rayleigh scattering and almost nothing else: measured off
/// a noon frame, a shaded road came back with fifty times more blue in it than
/// red. Not a cool shadow — a navy one.
///
/// Bounce is the missing red. It is sunlight, so it carries the sun's colour,
/// and it scales with the sun rather than with the clock.
///
/// Three percent, and lower than the arithmetic alone would suggest, because it
/// is not the only correction: `render::spawn_atmosphere` also lifted the
/// planet's own ground albedo, which is the lower half of the environment map
/// and therefore the other place a warm, groundward fill can come from.
///
/// It is no longer *directionless*, and that is the last thing wrong with it.
/// Three percent of a hundred thousand lux is three thousand lux of white
/// arriving equally from every direction at once, which lands identically on a
/// wall in a courtyard, a wall on the shaded side of a street and a wall in an
/// open field — and lifting every shaded surface in the frame by the same
/// amount is precisely how a renderer produces a flat, milky picture. So most
/// of it moved into [`Bounce`], a second directional light that comes from the
/// side the sun is *not* on. What is left here is the small residue that has no
/// direction in reality either.
const BOUNCE: f32 = 0.03;

/// How much of [`BOUNCE`] is left as a directionless term.
///
/// Not zero. A street canyon does scatter light around corners, and a fill that
/// is purely directional leaves a surface facing at ninety degrees to it with
/// nothing at all — which is the opposite failure and looks like a lighting bug
/// rather than like flatness.
///
/// Measured rather than guessed: at a fifth, the back of an arcade and the
/// underside of an awning went to true black, and 0.9% of a daylight frame
/// clipped at the bottom against 0.01% before the split. Three tenths keeps
/// them off the floor while still leaving the directional half more than twice
/// the flat one, which is the ratio the whole change exists for.
const BOUNCE_FLAT: f32 = 0.30;

/// How far below the horizon the bounce fill comes from.
///
/// The light a shaded facade actually receives in a sunlit street comes off the
/// sunlit facade opposite it and off the pavement in between, so it arrives
/// from the far side of the street and from below. Modelling that as one more
/// directional light is a cheat — a real bounce is a whole hemisphere — but it
/// is a cheat with the right *shape*: the shaded side of a building is lit, the
/// sunlit side gains nothing it did not already have, and an eave or a balcony
/// finally casts something onto the wall under it.
const BOUNCE_TILT: f32 = 0.30;

/// How bright it is outside: 0 at night, 1 in full sun.
///
/// Distinct from [`daylight`], which only knows where the sun is. A solid
/// overcast at noon is a dark day, and the city's windows come on for it.
pub fn brightness(hours: f32, cover: f32) -> f32 {
    daylight(hours) * (1.0 - 0.50 * cover.clamp(0.0, 1.0).powf(1.6))
}

/// How much of the sun a pavement and a plastered wall send back, per channel.
///
/// Not white. Bounced light is coloured by what it bounced off, and a street is
/// asphalt, stone slabs and rendered walls — which is to say warm grey. This is
/// what stops the fill reading as a second, weaker sun.
fn ground_bounce() -> Vec3 {
    Vec3::new(1.0, 0.90, 0.76)
}

/// A directional light concentrates its whole illuminance on the surfaces
/// facing it, where a hemisphere of bounce would have spread the same energy
/// over everything facing broadly upward and outward. Dividing by roughly the
/// cosine-weighted spread of that hemisphere is what keeps the total in the
/// same place after the change of model.
const BOUNCE_SPREAD: f32 = 1.6;

/// Where the bounce comes from, given where the sun is.
///
/// Away from the sun horizontally and up from below. Take a street with the sun
/// somewhere along +X: the facade whose normal points +X is the lit one, and it
/// throws light back into the +X hemisphere — across the street, onto the facade
/// whose normal points -X, which is the one in shade. So the direction a shaded
/// wall sees its fill arriving *from* is the sun's horizontal direction negated,
/// tilted down by [`BOUNCE_TILT`] because the pavement contributes too.
fn bounce_direction(sun: Dir3) -> Vec3 {
    let horizontal = Vec3::new(-sun.x, 0.0, -sun.z);
    // A sun straight overhead has no horizontal component worth normalising, and
    // at that hour the bounce genuinely does come from straight down.
    horizontal.try_normalize().map_or(Vec3::NEG_Y, |flat| {
        (flat - Vec3::Y * BOUNCE_TILT).normalize()
    })
}

fn sky_color(hours: f32, cover: f32) -> Color {
    let day = daylight(hours);
    let e = sun_elevation(hours);
    // Twilight peaks when the sun is near the horizon — and only through a gap
    // in the cloud. A sunset under solid overcast is grey, not orange.
    let dusk = (1.0 - (e.abs() / 0.30).min(1.0)) * day.max(0.15) * (1.0 - cover * 0.85);

    let night = Vec3::new(0.035, 0.045, 0.085);
    let noon = Vec3::new(0.48, 0.62, 0.85);
    let horizon = Vec3::new(0.85, 0.45, 0.22);

    let base = night.lerp(noon, day);
    let clear = base.lerp(horizon, dusk * 0.75);
    // Cloud takes the blue out of it, towards a flat luminous grey that keeps
    // some of the ambient brightness of the hour.
    let overcast = Vec3::splat(clear.element_sum() / 3.0).lerp(Vec3::new(0.55, 0.57, 0.60), day);
    let c = clear.lerp(overcast, cover.clamp(0.0, 1.0) * 0.8);
    Color::srgb(c.x, c.y, c.z)
}

fn sun_color(hours: f32, cover: f32) -> Color {
    let e = sun_elevation(hours);
    // Cloud is what the warmth is *seen through*. A low sun behind an overcast
    // is diffused into a flat white, so the amber goes with the shadows.
    let warmth = (1.0 - (e.abs() / 0.35).min(1.0)).clamp(0.0, 1.0) * (1.0 - cover * 0.9);
    let white = Vec3::new(1.0, 0.98, 0.94);
    let amber = Vec3::new(1.0, 0.62, 0.34);
    let c = white.lerp(amber, warmth);
    Color::srgb(c.x, c.y, c.z)
}

/// Colour the far edge of the streamed world fades into.
///
/// Not the same value as [`sky_color`], and the difference matters. Fog is
/// mixed into the shaded output *after* exposure, while the sky is radiance the
/// camera meters — so quoting the sky's own brightness here paints a milky band
/// noticeably brighter than the sky behind it.
///
/// Nor the same *hue*. By day it was the blue from overhead, and the hills over
/// the town, which are always in this fog, stood round it like a sea. Low in
/// the sky one looks through all of the haze there is and the blue goes to
/// milk, so most of it goes here too.
///
/// And it is not quite opaque. It has one thing to hide, a chunk arriving nine
/// hundred metres off, and that is hidden at seven eighths; the last eighth is
/// all the hills have to show that there are woods and fields on them.
fn fog_color(hours: f32, cover: f32) -> Color {
    let sky = LinearRgba::from(sky_color(hours, cover));
    let milk = LinearRgba::gray(sky.luminance());
    let day = daylight(hours);
    // Brighter by day than it was, because the horizon is; the night's figure
    // was right and is left alone.
    let mut haze = sky.mix(&milk, 0.5 * day) * 0.42f32.lerp(0.62, day);
    haze.alpha = 0.86;
    haze.into()
}

pub struct TimeOfDayPlugin;

impl Plugin for TimeOfDayPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Startup, spawn_sun).add_systems(
            Update,
            (attach_fog, advance_clock, apply_sky, light_windows).chain(),
        );
    }
}

fn spawn_sun(mut commands: Commands, config: Res<GameConfig>) {
    commands.insert_resource(TimeOfDay {
        hours: config.world.start_hour,
        paused: false,
    });
    commands.spawn((
        Name::new("Sun"),
        Sun,
        DirectionalLight {
            illuminance: 12_000.0,
            shadow_maps_enabled: true,
            ..default()
        },
        // A sun to actually look at, drawn into the atmosphere at the light's
        // own direction and angular size.
        bevy::light::SunDisk::EARTH,
        Transform::default(),
    ));

    commands.spawn((
        Name::new("Bounce"),
        Bounce,
        DirectionalLight {
            illuminance: 0.0,
            // Never. A fill is an admission that the real light path is not
            // being traced, and a shadow map on it would be an admission with
            // a second cascade set to pay for — the whole point of the term is
            // that it reaches where the beam does not.
            shadow_maps_enabled: false,
            ..default()
        },
        Transform::default(),
    ));
}

/// Every 3D camera gets fog; `apply_sky` then keeps it matched to the sky.
fn attach_fog(
    mut commands: Commands,
    cameras: Query<Entity, (With<crate::player::camera::CameraRig>, Without<DistanceFog>)>,
) {
    for camera in &cameras {
        commands.entity(camera).insert(DistanceFog {
            color: Color::BLACK,
            falloff: FogFalloff::Linear {
                start: 1.0,
                end: 2.0,
            },
            ..default()
        });
    }
}

fn advance_clock(time: Res<Time>, config: Res<GameConfig>, mut clock: ResMut<TimeOfDay>) {
    if crate::multiplayer::active() {
        return;
    }
    if clock.paused || config.world.day_length_seconds <= 0.0 {
        return;
    }
    let hours_per_second = 24.0 / config.world.day_length_seconds;
    clock.hours = (clock.hours + time.delta_secs() * hours_per_second).rem_euclid(24.0);
}

fn apply_sky(
    clock: Res<TimeOfDay>,
    weather: Res<Weather>,
    shading: Res<super::sky::CloudShade>,
    config: Res<GameConfig>,
    mut clear: ResMut<ClearColor>,
    mut ambient: ResMut<GlobalAmbientLight>,
    mut lights: ParamSet<(
        Query<(&mut Transform, &mut DirectionalLight), With<Sun>>,
        Query<(&mut Transform, &mut DirectionalLight), With<Bounce>>,
    )>,
    mut fog: Query<&mut DistanceFog>,
) {
    let hours = clock.hours;
    let cover = weather.cover.clamp(0.0, 1.0);
    let day = daylight(hours);
    let sky = sky_color(hours, cover);

    clear.0 = sky;

    let dir = sun_direction(hours);
    // The beam dies *at* the horizon, not with the daylight. Civil twilight is
    // sky light, and the atmosphere and ambient carry it; a below-horizon
    // DirectionalLight with its shadows off would shine through the city from
    // underneath. The short ramp is so the last of the direct light fades over
    // a few game-minutes instead of switching off.
    let beam = (sun_elevation(hours) / 0.03).clamp(0.0, 1.0);
    // And whatever is between this street and the sun right now. `cover` is
    // the *average* sky; this is the cloud that happens to be in the way, and
    // it is the difference between weather that is a setting and weather that
    // is happening. Only the beam is dimmed: what is left under a cumulus is
    // skylight, which is why a cloud's shadow is blue and not black.
    let sunlight = SUN_LUX * day * beam * sunlight_through(cover) * shading.0;

    // The flat ambient term has three jobs and they belong to different hours.
    //
    // At night it is a floor: with no sun and no sky worth speaking of, an unlit
    // face would be pure black and the city would stop being readable. It is
    // blue there, because at that hour the sky really is all it stands for. It
    // is also higher than it looks, because it inherited a job: the sun used to
    // keep a 300 lx floor all night from a clamped, slowly circling position,
    // and part of what that phantom beam did was keep night facades legible.
    // That light belongs here, where it has no direction.
    //
    // Under cloud it is the honest description of the light: an overcast sky has
    // no direction, and a flat term is exactly what it is.
    //
    // And in clear sun it is *bounce* — see [`BOUNCE`], which is the term that
    // used to be a flat five hundred lux at every hour of the day.
    ambient.color = Color::srgb(0.35 + 0.53 * day, 0.42 + 0.42 * day, 0.58 + 0.16 * day);
    ambient.brightness = 240.0 * (1.0 - day)
        + BOUNCE * BOUNCE_FLAT * sunlight
        + 150.0 * day * cover * skylight_gain(cover);

    for (mut transform, mut light) in &mut lights.p0() {
        // Honestly below the horizon at night. This used to clamp the sun to
        // 2.9° above it "so shadow cascades stay sane", which left the azimuth
        // sweeping on through the night — the atmosphere drew a twilight glow
        // that circled the city until dawn, and the disc bloomed a halo from
        // whichever direction it had reached. The cascades are kept sane by
        // switching the shadow maps off with the beam instead.
        *transform = Transform::from_translation(dir * 400.0).looking_to(-dir, Vec3::Y);
        // Lux, for real. Direct sunlight is about a hundred thousand of them,
        // and the camera is metered for exactly that — see `render`. No floor:
        // at zero the disc and the volumetric shafts extinguish themselves,
        // which is what lets the night sky belong to the lamps. The "not pitch
        // black" duty the old 300 lx floor did from a phantom direction is
        // ambient's now, above.
        light.illuminance = sunlight;
        light.color = sun_color(hours, cover);
        light.shadow_maps_enabled = beam > 0.0;
    }

    // And the same sunlight, arriving from the other side of the street after
    // one bounce. `bounce_direction` is where it comes *from*; the light points
    // the other way, exactly as the sun does.
    let up = bounce_direction(dir);
    let lit = sun_color(hours, cover).to_linear().to_vec3() * ground_bounce();
    for (mut transform, mut light) in &mut lights.p1() {
        *transform = Transform::from_translation(up * 400.0).looking_to(-up, Vec3::Y);
        // Under a solid overcast there is no beam to bounce and no direction
        // for it to come from — the flat term and the sky map are the honest
        // description then, and this fades out with the same `sunlight` the
        // shadows do.
        light.illuminance = BOUNCE * (1.0 - BOUNCE_FLAT) * sunlight * BOUNCE_SPREAD;
        light.color = LinearRgba::rgb(lit.x, lit.y, lit.z).into();
    }

    // Fog hides the far edge of the streamed area, so chunks pop in inside haze
    // instead of appearing out of clear air. It is a tight band right at that
    // edge and nothing more: the atmosphere's aerial perspective already does
    // the honest middle-distance haze, and stacking a second one over it turned
    // every long street into smog.
    //
    // Cloud and rain pull that band in. Visibility really does close down in
    // weather, and it is what puts the far edge of the city under the same
    // overcast `world::sky` is drawing overhead.
    let far = config.world.stream_radius;
    let closing = 1.0 - 0.34 * cover - 0.22 * weather.rain;
    let haze = fog_color(hours, cover);
    for mut f in &mut fog {
        f.color = haze;
        f.falloff = FogFalloff::Linear {
            start: far * 0.80 * closing,
            end: far * 1.02 * closing,
        };
    }
}

/// Turns the city's windows on after dark.
///
/// *Which* windows are lit is baked into each facade's emissive mask and never
/// changes; only the strength moves. So a whole skyline coming up at dusk costs
/// one pass over a few dozen facade materials, not anything per building.
///
/// The threshold matters: writing to a material re-uploads its uniform, and a
/// continuous day/night ramp would otherwise re-upload all of them every frame
/// for a change too small to see.
fn light_windows(
    clock: Res<TimeOfDay>,
    weather: Res<Weather>,
    assets: Option<Res<CityAssets>>,
    mut materials: ResMut<Assets<crate::world::facade::FacadeMaterial>>,
    mut applied: Local<Option<f32>>,
) {
    // The city is generated a frame or two before this first runs.
    let Some(assets) = assets else { return };

    // Against how bright it is *outside*, not against the clock: an office
    // turns its lights on for a dark afternoon as well as for the evening.
    // Never quite zero. At noon this went to nothing and every window in the
    // city became a flat dark rectangle — which is what glass looks like from
    // *inside* a lit room, and the exact opposite of what it looks like from a
    // sunlit street. A pane in daylight is a dim room plus a reflection of the
    // street, and the room half of that is what this floor is: a shopfront that
    // reads as having something behind it rather than as a hole in the wall.
    let level = (1.0 - brightness(clock.hours, weather.cover)).max(DAYLIT_PANE);
    if applied.is_some_and(|last: f32| (last - level).abs() < 0.01) {
        return;
    }
    *applied = Some(level);

    // White, because the mask carries each window's own colour.
    let glow = level * WINDOW_GLOW;
    for handle in assets.building_materials() {
        if let Some(mut material) = materials.get_mut(handle) {
            material.base.emissive = LinearRgba::rgb(glow, glow, glow);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sun_is_up_at_noon_and_down_at_midnight() {
        // Not ±1 at the extremes: the declination caps the arc at about 71°.
        assert!(sun_elevation(12.0) > 0.9);
        assert!(sun_elevation(0.0) < -0.9);
        assert!(sun_elevation(6.0).abs() < 1e-5);
        assert!(sun_elevation(18.0).abs() < 1e-5);
    }

    /// The regression the halo bug taught. The sun used to be clamped 2.9°
    /// above the horizon all night while its azimuth swept on, so the
    /// atmosphere glowed from a direction that circled the city until dawn.
    #[test]
    fn the_night_sun_is_honestly_below_the_horizon() {
        for h in [19.0, 21.5, 0.0, 3.0, 5.0] {
            assert!(sun_elevation(h) < 0.0, "sun should be down at {h}h");
        }
    }

    /// The elevation everything ramps on is the `y` of the direction the light
    /// is actually pointed along — one parameterisation, no second opinion.
    #[test]
    fn the_elevation_is_the_direction_being_drawn() {
        for h in 0..24 {
            let h = h as f32;
            assert_eq!(sun_elevation(h), sun_direction(h).y);
        }
    }

    /// The two things `WINDOW_GLOW` has to buy, held against the threshold
    /// bloom actually uses. Emissive skips the exposure entirely on the
    /// deferred path, so these are white points rather than nits — see the
    /// constant. Anyone who reads it as a radiance and "corrects" it to a
    /// plausible number of nits turns the city into a floodlight, which is
    /// exactly what happened once.
    #[test]
    fn a_lit_window_reads_as_a_light_source_after_dark_and_not_before() {
        use crate::render::BLOOM_THRESHOLD;

        let at_night = (1.0 - brightness(1.0, 0.0)) * WINDOW_GLOW;
        assert!(
            at_night > BLOOM_THRESHOLD,
            "a fully lit window comes out at {at_night}, under the bloom threshold"
        );
        // The facade shader shades the emissive by the same factor it shades
        // the room behind it, down to about 0.28 for a pane seen at an angle
        // into a side wall. Even the dimmest of those has to stay a light.
        assert!(at_night * 0.28 > 0.5, "the dim panes go out");

        // And in the middle of a clear afternoon a window is a window.
        let by_day = (1.0 - brightness(15.0, 0.0)) * WINDOW_GLOW;
        assert!(by_day < 0.5, "windows glow in daylight at {by_day}");
    }

    /// The fill has to come from somewhere a bounce could have come from: away
    /// from the sun horizontally, because the wall it lights is the one facing
    /// away from the sun, and from below, because the pavement is down there.
    /// A fill on the sun's own side would be a second sun, and would light
    /// exactly the surfaces that need it least.
    #[test]
    fn the_bounce_arrives_from_the_shaded_side_of_the_street() {
        for hour in [7.0f32, 9.0, 12.0, 15.0, 17.0] {
            let sun = sun_direction(hour);
            let bounce = bounce_direction(sun);
            assert!(
                bounce.y < 0.0,
                "at {hour}h the bounce comes from above: {bounce:?}"
            );
            let horizontal = Vec2::new(sun.x, sun.z).dot(Vec2::new(bounce.x, bounce.z));
            assert!(
                horizontal < 0.0,
                "at {hour}h the bounce is on the sun's own side: {horizontal}"
            );
            assert!((bounce.length() - 1.0).abs() < 1e-5);
        }
    }

    /// And the two fills together are the one bounce they were split out of.
    /// Splitting a term into a directional half and a flat half is only honest
    /// if the halves still add up; the alternative is a quiet change in overall
    /// brightness dressed up as a change in direction.
    #[test]
    fn the_directional_and_flat_halves_of_the_bounce_add_up() {
        assert!((0.0..1.0).contains(&BOUNCE_FLAT));
        let flat = BOUNCE * BOUNCE_FLAT;
        let directional = BOUNCE * (1.0 - BOUNCE_FLAT);
        assert!((flat + directional - BOUNCE).abs() < 1e-6);
        assert!(
            directional > flat * 2.0,
            "most of a street's bounce has a direction"
        );
    }

    #[test]
    fn windows_are_lit_at_night_and_dark_at_noon() {
        assert_eq!((1.0 - brightness(12.0, 0.0)) * WINDOW_GLOW, 0.0);
        assert_eq!((1.0 - brightness(1.0, 0.0)) * WINDOW_GLOW, WINDOW_GLOW);
        // And they come up through dusk rather than snapping on.
        let dusk = 1.0 - brightness(17.5, 0.0);
        assert!(dusk > 0.0 && dusk < 1.0, "dusk should be partial: {dusk}");
    }

    #[test]
    fn a_dark_afternoon_turns_the_lights_on() {
        let clear = brightness(13.0, 0.0);
        let storm = brightness(13.0, 1.0);
        assert!(storm < clear, "an overcast noon is not a bright one");
        assert!(storm > 0.35, "but it is still daytime, not dusk");
    }

    /// The direct beam and the skylight trade against each other. If both fell
    /// together, an overcast city would go dark instead of going flat — the
    /// single most common way weather is got wrong.
    #[test]
    fn cloud_moves_light_from_the_sun_to_the_sky_rather_than_removing_it() {
        assert_eq!(sunlight_through(0.0), 1.0);
        assert_eq!(skylight_gain(0.0), 1.0);
        assert!(
            sunlight_through(1.0) < 0.15,
            "an overcast sun still shadows"
        );
        assert!(skylight_gain(1.0) > 1.5, "and the sky did not pick it up");
        for cover in 0..=10 {
            let cover = cover as f32 / 10.0;
            assert!((0.0..=1.0).contains(&sunlight_through(cover)));
            assert!(skylight_gain(cover) >= 1.0);
        }
    }

    /// A sunset seen through solid overcast is grey. Getting this wrong gives an
    /// amber-lit rainstorm, which is the tell that cover was wired to brightness
    /// and nothing else.
    #[test]
    fn the_warmth_of_a_low_sun_needs_a_gap_in_the_cloud() {
        let warmth = |cover| {
            let c = Srgba::from(sun_color(18.0, cover));
            c.red - c.blue
        };
        assert!(
            warmth(0.0) > 0.5,
            "a low clear sun is amber: {}",
            warmth(0.0)
        );
        assert!(
            warmth(1.0) < warmth(0.0) * 0.25,
            "an overcast one still is: {}",
            warmth(1.0)
        );
    }

    #[test]
    fn daylight_is_clamped_and_dark_at_night() {
        assert_eq!(daylight(12.0), 1.0);
        assert_eq!(daylight(2.0), 0.0);
        for h in 0..240 {
            let d = daylight(h as f32 * 0.1);
            assert!((0.0..=1.0).contains(&d), "daylight out of range at {h}");
        }
    }
}
