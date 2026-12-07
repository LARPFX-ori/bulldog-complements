# Catálogo de Plug-ins — Bulldog Complements

Todos os identificadores OpenFX seguem o prefixo `br.com.bulldog.complements.<suite>.<efeito>` e são validados automaticamente pela CI (`bulldog_packager validate-catalog`).

| Suíte | Bundle | Identificador OpenFX | Nome de Exibição | Contexto | RoD/RoI | IsIdentity | Backend | Status |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| **Continuus** | `BulldogContinuus.ofx.bundle` | `br.com.bulldog.complements.continuus.soft_blur` | Bulldog Soft Blur | Filter | Expande | Sim (`radius=0` ou `mix=0`) | CPU (rayon) | Implementado |
| **Continuus** | `BulldogContinuus.ofx.bundle` | `br.com.bulldog.complements.continuus.brightness_matte` | Bulldog Brightness Matte | Filter | Preserva | Sim (`threshold=0`, `softness=0`, sem inverter) | CPU (rayon) | Implementado |
| **Continuus** | `BulldogContinuus.ofx.bundle` | `br.com.bulldog.complements.continuus.color_matte` | Bulldog Color Matte | Filter | Preserva | Sim (`tolerance=0`, `softness=0`, `despill=0`, sem inverter) | CPU (rayon) | Implementado |
| **Continuus** | `BulldogContinuus.ofx.bundle` | `br.com.bulldog.complements.continuus.detail_sharpen` | Bulldog Detail Sharpen | Filter | Preserva | Sim (`amount=0` ou `radius=0`) | CPU (rayon) | Implementado |
| **Continuus** | `BulldogContinuus.ofx.bundle` | `br.com.bulldog.complements.continuus.kinetic_blur` | Bulldog Kinetic Blur | Filter | Preserva | Sim (`amount=0`) | CPU (rayon) | Implementado |
| **Sapphirus** | `BulldogSapphirus.ofx.bundle` | `br.com.bulldog.complements.sapphirus.optical_glow` | Bulldog Optical Glow | Filter | Expande | Sim (`intensity=0`) | CPU (rayon) | Implementado |
| **Sapphirus** | `BulldogSapphirus.ofx.bundle` | `br.com.bulldog.complements.sapphirus.stray_light` | Bulldog Stray Light | Filter | Preserva | Sim (`intensity=0`) | CPU (rayon) | Implementado |
| **Sapphirus** | `BulldogSapphirus.ofx.bundle` | `br.com.bulldog.complements.sapphirus.chromatic_split` | Bulldog Chromatic Split | Filter | Preserva | Sim (`strength=0` ou todos os shifts em `0`) | CPU (rayon) | Implementado |
| **Sapphirus** | `BulldogSapphirus.ofx.bundle` | `br.com.bulldog.complements.sapphirus.radial_beams` | Bulldog Radial Beams | Filter | Preserva | Sim (`intensity=0` ou `length=0`) | CPU (rayon) | Implementado |
| **Dulcia Nitentia** | `BulldogDulciaNitentia.ofx.bundle` | `br.com.bulldog.complements.dulcia_nitentia.optical_vignette` | Bulldog Optical Vignette | Filter | Preserva | Sim (`strength=0` e `grain=0`) | CPU (rayon) | Implementado |
| **Dulcia Nitentia** | `BulldogDulciaNitentia.ofx.bundle` | `br.com.bulldog.complements.dulcia_nitentia.cdl_grade` | Bulldog Tone Wheels | Filter | Preserva | Sim (slope=1, offset=0, power=1, saturation=1) | CPU (rayon) | Implementado |
| **Dulcia Nitentia** | `BulldogDulciaNitentia.ofx.bundle` | `br.com.bulldog.complements.dulcia_nitentia.tone_tint` | Bulldog Tone Tint | Filter | Preserva | Sim (`mix=0`) | CPU (rayon) | Implementado |
| **Dulcia Nitentia** | `BulldogDulciaNitentia.ofx.bundle` | `br.com.bulldog.complements.dulcia_nitentia.silver_retain` | Bulldog Silver Retain | Filter | Preserva | Sim (`amount=0`) | CPU (rayon) | Implementado |
| **Dulcia Nitentia** | `BulldogDulciaNitentia.ofx.bundle` | `br.com.bulldog.complements.dulcia_nitentia.film_scatter` | Bulldog Film Scatter | Filter | Expande | Sim (`intensity=0` ou `radius=0`) | CPU (rayon) | Implementado |
| **Dulcia Nitentia** | `BulldogDulciaNitentia.ofx.bundle` | `br.com.bulldog.complements.dulcia_nitentia.focal_tilt` | Bulldog Focal Tilt | Filter | Preserva | Sim (`blur_radius=0` e `saturation_boost=0`) | CPU (rayon) | Implementado |
| **Dulcia Nitentia** | `BulldogDulciaNitentia.ofx.bundle` | `br.com.bulldog.complements.dulcia_nitentia.hue_isolate` | Bulldog Hue Isolate | Filter | Preserva | Sim (`hue_shift=0`, saturação interna/externa `1`) | CPU (rayon) | Implementado |
| **Caeruleus Nebulosus** | `BulldogCaeruleusNebulosus.ofx.bundle` | `br.com.bulldog.complements.caeruleus_nebulosus.letterbox_matte` | Bulldog Letterbox Matte | Filter | Preserva | Sim (`bar_height=0` ou `opacity=0`) | CPU (rayon) | Implementado |
| **Caeruleus Nebulosus** | `BulldogCaeruleusNebulosus.ofx.bundle` | `br.com.bulldog.complements.caeruleus_nebulosus.shape_matte` | Bulldog Shape Matte | Filter | Preserva | Sim (`opacity=0`) | CPU (rayon) | Implementado |
| **Caeruleus Nebulosus** | `BulldogCaeruleusNebulosus.ofx.bundle` | `br.com.bulldog.complements.caeruleus_nebulosus.drop_cast` | Bulldog Drop Cast | Filter | Expande | Sim (`opacity=0`, sem `shadow_only`) | CPU (rayon) | Implementado |
| **Caeruleus Nebulosus** | `BulldogCaeruleusNebulosus.ofx.bundle` | `br.com.bulldog.complements.caeruleus_nebulosus.inset_frame` | Bulldog Inset Frame | Filter | Preserva | Sim (`scale=1`, centro, sem recorte/borda/raio) | CPU (rayon) | Implementado |
| **Caeruleus Nebulosus** | `BulldogCaeruleusNebulosus.ofx.bundle` | `br.com.bulldog.complements.caeruleus_nebulosus.edge_stroke` | Bulldog Edge Stroke | Filter | Expande (Externo/Centrado) | Sim (`width=0` ou `opacity=0`, sem `stroke_only`) | CPU (rayon) | Implementado |
| **3D Transitions** | `BulldogTransitions3d.ofx.bundle` | `br.com.bulldog.complements.transitions_3d.cube_spin` | Bulldog 3D Cube Spin | Transition | União | Sim (`0.0`→From, `1.0`→To) | CPU (rayon) | Implementado |
| **3D Transitions** | `BulldogTransitions3d.ofx.bundle` | `br.com.bulldog.complements.transitions_3d.panel_flip` | Bulldog Panel Flip | Transition | União | Sim (`0.0`→From, `1.0`→To) | CPU (rayon) | Implementado |
| **3D Transitions** | `BulldogTransitions3d.ofx.bundle` | `br.com.bulldog.complements.transitions_3d.tile_cascade` | Bulldog Tile Cascade | Transition | União | Sim (`0.0`→From, `1.0`→To) | CPU (rayon) | Implementado |
| **3D Transitions** | `BulldogTransitions3d.ofx.bundle` | `br.com.bulldog.complements.transitions_3d.slat_turn` | Bulldog Slat Turn | Transition | União | Sim (`0.0`→From, `1.0`→To) | CPU (rayon) | Implementado |
| **TrackerMan** | `BulldogTrackerMan.ofx.bundle` | `br.com.bulldog.complements.tracker_man.planar_transform` | Bulldog Planar Transform | Filter | Preserva | Sim (transformação neutra) | CPU (rayon) | Implementado |
| **TrackerMan** | `BulldogTrackerMan.ofx.bundle` | `br.com.bulldog.complements.tracker_man.lens_undistort` | Bulldog Lens Undistort | Filter | Preserva | Sim (`k1=0`, `k2=0`, `zoom=1`) | CPU (rayon) | Implementado |
| **TrackerMan** | `BulldogTrackerMan.ofx.bundle` | `br.com.bulldog.complements.tracker_man.corner_insert` | Bulldog Corner Insert | Filter | Preserva | Sim (4 cantos neutros, `edge_softness=0`) | CPU (rayon) | Implementado |
| **Glass Brokers** | `BulldogGlassBrokers.ofx.bundle` | `br.com.bulldog.complements.glass_brokers.facet_wipe` | Bulldog Facet Wipe 3D | Transition | União | Sim (`0.0`→From, `1.0`→To) | CPU (rayon) | Implementado |
| **Glass Brokers** | `BulldogGlassBrokers.ofx.bundle` | `br.com.bulldog.complements.glass_brokers.pixel_smear` | Bulldog Pixel Smear | Filter | Preserva | Sim (`position=1`) | CPU (rayon) | Implementado |
| **Glass Brokers** | `BulldogGlassBrokers.ofx.bundle` | `br.com.bulldog.complements.glass_brokers.sector_mirror` | Bulldog Sector Mirror | Filter | Preserva | Sim (`mix=0`) | CPU (rayon) | Implementado |
| **Glass Brokers** | `BulldogGlassBrokers.ofx.bundle` | `br.com.bulldog.complements.glass_brokers.voronoi_fracture` | Bulldog Voronoi Fracture | Transition | União | Sim (`0.0`→From, `1.0`→To) | CPU (rayon) | Implementado |
| **Glass Brokers** | `BulldogGlassBrokers.ofx.bundle` | `br.com.bulldog.complements.glass_brokers.fluid_refract` | Bulldog Fluid Refract | Filter | Preserva | Sim (`amplitude=0`) | CPU (rayon) | Implementado |
| **Universum** | `BulldogUniversum.ofx.bundle` | `br.com.bulldog.complements.universum.signal_drift` | Bulldog Signal Drift | Filter | Preserva | Sim (`intensity=0`) | CPU (rayon) | Implementado |
| **Universum** | `BulldogUniversum.ofx.bundle` | `br.com.bulldog.complements.universum.pattern_reveal` | Bulldog Pattern Reveal | Transition | União | Sim (`0.0`→From, `1.0`→To) | CPU (rayon) | Implementado |
| **Universum** | `BulldogUniversum.ofx.bundle` | `br.com.bulldog.complements.universum.pixel_blocks` | Bulldog Pixel Blocks | Filter | Preserva | Sim (`block_size=0`) | CPU (rayon) | Implementado |
| **Universum** | `BulldogUniversum.ofx.bundle` | `br.com.bulldog.complements.universum.frame_tremor` | Bulldog Frame Tremor | Filter | Preserva | Sim (`amplitude=0` e `rotation=0`) | CPU (rayon) | Implementado |
| **Universum** | `BulldogUniversum.ofx.bundle` | `br.com.bulldog.complements.universum.ink_contour` | Bulldog Ink Contour | Filter | Preserva | Sim (`mix=0`) | CPU (rayon) | Implementado |
| **Universum** | `BulldogUniversum.ofx.bundle` | `br.com.bulldog.complements.universum.whip_shift` | Bulldog Whip Shift | Transition | União | Sim (`0.0`→From, `1.0`→To) | CPU (rayon) | Implementado |
| **Particulae Legales** | `BulldogParticulaeLegales.ofx.bundle` | `br.com.bulldog.complements.particulae_legales.ambient_embers` | Bulldog Ambient Embers | Filter | Preserva | Sim (`density=0`) | CPU (rayon) | Implementado |
| **Particulae Legales** | `BulldogParticulaeLegales.ofx.bundle` | `br.com.bulldog.complements.particulae_legales.weather_drift` | Bulldog Weather Drift | Filter | Preserva | Sim (`density=0`) | CPU (rayon) | Implementado |
