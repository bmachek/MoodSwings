# Credits

Mood Swings is an original work. The city, the vehicles, the crowd, every
texture and every face are generated at runtime from a seed — there is no
third-party art in this repository and no trademark is used.

There are now four exceptions, and the last three arrived with Landshut — see
*Map data*, *Relief* and *Eaves and roofs* below. Everything else still holds.

The one thing the game does not make for itself is sound. Every sound in the
bank is a **CC0 1.0** recording made by somebody else, fetched by
`tools/fetch-materials.sh` (or `tools/fetch-materials.bat`) into
`assets/sounds/`, which is gitignored. The optional scanned PBR material sets
are CC0 too.

CC0 asks for nothing — no attribution, no notice, no conditions. Everybody
below is named anyway, because the whole cast of this city speaks with
borrowed voices and it would be a poor joke to pretend otherwise.

`tools/fetch-materials.sh` is the authoritative list: it carries the exact URL
of every file, and the comments there say what each one is doing in the game.
This page is the human-readable version of it.

## Materials — [ambientCG](https://ambientcg.com), CC0 1.0

Fifteen scanned PBR sets, at 2K JPEG: `Asphalt031`, `PavingStones138`,
`PavingStones151`, `Concrete034`, `Concrete046`, `Bricks097`, `Bricks104`,
`Bricks075A`, `PaintedPlaster006`, `PaintedPlaster017`, `Plaster001`,
`RoofingTiles014A`, `Bark001`, `Gravel023`, `Grass005`.

These are an *optional* upgrade. `world::texture` paints a procedural stand-in
for anything missing, and a fresh clone that never runs the fetch script
renders a complete city.

## Sound — [OpenGameArt](https://opengameart.org), CC0 1.0

- **qubodup** — the crash, and the car pack the engine loop and door slam come
  out of.
- **rubberduck** — two CC0 SFX hundreds: the footstep, the highway loop that
  *is* the city's traffic bed, the forecourt machine hum, and the cough, spit
  and burp in the taunt rotation.
- The boing, the bicycle horn that every car in the city is fitted with, the
  chunky explosion, the park birdsong and river, and the shouting crowd behind
  the barricades.

## Sound — [Freesound](https://freesound.org), CC0 1.0

Fetched from the CDN preview (128 kbps MP3) rather than the original, because
original downloads sit behind a login and the previews do not. The licence is
the same either way, and the bank remixes everything to mono at its own rate
on load.

- **Reitanna** — the giggles, the grumbles, one of the whistles, and the
  tongue raspberry that is half the game's verb. More of this city's voice
  than anybody else's.
- **elle-trudgett**, **elijahgoodson**, **Willygoat**, **OwlStorm** — the rest
  of the whistles: the innocent one, the tune, the calm one, the wolf whistle.
- **Rocotilos**, **lipalearning**, **ssierra1202**, **WakuWakuWakuWaku**,
  **punisherman** — the curses, which are angry grunts.
- **kanyonwyvern** — the gasp.
- **dodrio** — the murmur series: wordless small talk for the indifferent
  middle of the mood scale.
- **theuncertainman** — the apology, the one recording in the bank with an
  actual word in it.
- **Blubberfreak** — the fart.
- **mefrancis13**, **bbrocer** — the retch and the gag, which belong to one
  particular gentleman and are kept out of the general rotation.
- **v0idation** — the swanee whistle a launched flummi rides through the air.
- **magnuswaker** — the jaw-harp twang of a street prop leaving its bolts.
- **audible-edge** — real tyres squealing round a real corner.
- **mycompasstv** — restaurant chatter, hung on the frontages.
- **kyles** — a basketball dribbled on real tarmac, for the courts.
- **fimrod** — the warehouse drone over the industrial blocks.
- **kwahmah_02**, **skymary** — the dog's bark and the cat's meow, one take
  each, pitched per animal the same way the crowd's voices are.
- **deadrobotmusic** — the strummed acoustic loop the busker plays whenever
  the street grants him an audience.
- **Kodack** — the camera shutter click, one decisive moment at a time.
- **Jackie-makes-noiz** — the porch mandolin that hangs over Klein-Neapel.
- **f-r-a-g-i-l-e** — the lotus guzheng that hangs over the Fernost-Viertel.

## Map data — [OpenStreetMap](https://www.openstreetmap.org), ODbL 1.0

`assets/cities/landshut.ron` is Landshut itself, in a square about two
kilometres across centred on the Altstadt:

- three hundred and eighty streets with their real names, widths and
  surfaces, the widths capped to what fits between the houses;
- two thousand nine hundred and fifty buildings where they really stand, each
  polygon cut into the rectangles that cover it (an L is two, a courtyard
  block four), with the storeys the mappers counted, what the tags say it is
  for, and the roof shape where anybody recorded one;
- the Isar and its arms — Große Isar, Kleine Isar — and the mill races;
- eighty-five pieces of open ground: the parks, the pitches, the allotments,
  the cemetery;
- and the shape of the ground — see *Relief*.

It is baked from Overpass extracts by `tools/fetch-city.sh`, which downloads
them, and `tools/bake-city.py`, which projects them into metres. The
buildings come from the [Overture Maps](https://overturemaps.org) buildings
theme, fetched by `tools/fetch-overture.py`: the OpenStreetMap footprints,
plus the ones Microsoft traced from imagery where nobody has mapped a shed by
hand. Overture publishes the theme as a whole under ODbL 1.0 — **© OpenStreetMap
contributors** and **© Microsoft** — so the baked file's licence does not change.

**Map data © OpenStreetMap contributors**, licensed under the
[Open Database Licence 1.0](https://opendatacommons.org/licenses/odbl/1-0/).

This is the one asset in the repository that is not CC0, and it is the one
asset that could not be: nobody can generate a real town from a seed. Three
things follow from the licence and all three are done rather than promised.

The attribution is *carried*: it is in the header of the baked file, in the log
line `world::atlas` prints every time the city loads, and here.

The baked file is a **derived database** and stays under ODbL. Anyone who takes
it — or a further derivative of it — has the same obligations: attribute
OpenStreetMap, and keep any adapted database under ODbL.

The *game* is not a derived database. Screenshots, recordings and the rendered
world are Produced Works, which ODbL allows under any terms; the game's own
code stays GPL-3.0-or-later as it always was.

No points of interest were taken, and the only addresses are those of the listed
houses in `tools/landshut-fronts.tsv` (see *Fronts*); the seventy buildings a
person would walk across town to see keep their names, and the two thousand
nine hundred that make up the street walls are anonymous. Where the map has
no building, `world::streetside` invents one from the seed, and any
resemblance to the house actually standing there is a coincidence of
arithmetic.

## Relief — [Copernicus DEM](https://spacedata.copernicus.eu/collections/copernicus-digital-elevation-model) GLO-30

The `relief` section of the baked file is the ground under Landshut: the
Copernicus GLO-30 surface model, thirty metres a pixel, resampled onto a fine
grid over the town and a coarse one to the horizon and written as metres
above the valley floor. It is what puts the Hofberg behind St. Martin.

**Copernicus DEM GLO-30 © DLR e.V. 2010-2014 and © Airbus Defence and Space
GmbH 2014-2018, provided under COPERNICUS by the European Union and ESA; all
rights reserved.** It is free to use and to redistribute in a derived form on
condition of that notice, which the bake writes into the file's header and
which stands here. The tile is fetched by `tools/fetch-overture.py dem` from
the public bucket; nothing but the resampled grid is committed.

## Eaves and roofs — [Bayerische Vermessungsverwaltung](https://geodaten.bayern.de/opengeodata/), CC BY 4.0

How high the walls of Landshut stand, and the shape of the roof where no mapper
had recorded one, come from the Bavarian survey's 3D building model at level of
detail 2 (*3D-Gebäudemodelle, LoD2*):

**Datenquelle: Bayerische Vermessungsverwaltung – www.geodaten.bayern.de**,
licensed under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/deed.de).
Adapted: `tools/bake-city.py --eaves` lays the model over the map's buildings
and keeps one eaves height and one roof shape for each. None of the model's
geometry is committed, and none of its addresses. The tiles are fetched by
`tools/fetch-overture.py lod2`, and the notice is in the baked file's header.

## Fronts — the list of monuments and its photographers

What 351 listed houses of the old town look like from the street — how many
storeys, what the gable does, whether an oriel hangs off it, and which of
twelve plasters is nearest — is in `tools/landshut-fronts.tsv`, and
`tools/bake-city.py --fronts` writes it into the baked file.

The storeys come from the descriptions in the German Wikipedia's
[Liste der Baudenkmäler in Landshut-Altstadt](https://de.wikipedia.org/wiki/Liste_der_Baudenkm%C3%A4ler_in_Landshut-Altstadt),
by its authors, [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/deed.de),
which follows the list of the Bayerisches Landesamt für Denkmalpflege. The rest
was read by eye off the photographs that list links on Wikimedia Commons, nearly
all of them taken by **Rufus46** and **Gliwi**
([CC BY-SA 3.0](https://creativecommons.org/licenses/by-sa/3.0/deed.de)), who
between them have stood in front of every house in the Altstadt. Which building
an address belongs to was settled against the house numbers in OpenStreetMap,
© OpenStreetMap contributors, ODbL.

Facts were taken and nothing else: no sentence of the list and no photograph is
in this repository or in the game, and the colours are the game's own.

## Software

Built on [Bevy](https://bevyengine.org), with [Avian](https://github.com/Jondolf/avian)
for physics, [leafwing-input-manager](https://github.com/Leafwing-Studios/leafwing-input-manager)
for input, [bevy_egui](https://github.com/vladbat00/bevy_egui) for the developer
panel, and [rodio](https://github.com/RustAudio/rodio) underneath the mixer.
Their own licences travel with them; `cargo tree` and each crate's repository
are the authority.
