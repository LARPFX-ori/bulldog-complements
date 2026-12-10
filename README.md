# Bulldog Complements

Coleção open-source de plug-ins nativos **OpenFX (OFX 1.4)** de efeitos visuais, óptica, color grading, partículas, utilitários e transições 3D escrita em **Rust nativo**, desenvolvida em **sala limpa (*clean room*)** sob licença dual `MIT OR Apache-2.0`.

## Princípios de Engenharia

- **Zero Panic em Produção:** Nenhum `unwrap()`, `expect()`, `panic!()`, indexação não verificada ou unwind atravessando a fronteira C ABI (`catch_unwind` obrigatório em todos os pontos de entrada OpenFX).
- **Pipeline Óptico Linear `f32`:** Processamento interno em ponto flutuante linear com preservação de canal alfa (pré-multiplicado e reto), suporte nativo a RGBA 8-bit, 16-bit e 32-bit float, e suporte completo a `row_bytes` (*strides*) positivos, com padding e negativos.
- **Independência de Resolução e Determinismo:** Parâmetros espaciais normalizados e efeitos temporais (ruído, grão, partículas, transições) 100% determinísticos para acesso aleatório na timeline.
- **Desempenho em Qualquer Hardware:** Paralelismo seguro por linhas com `rayon`, pool de buffers reutilizáveis por instância, cancelamento cooperativo (`OfxAbort`) e backend GPU opcional `bulldog_gpu` (`wgpu`/WGSL) com fallback automático obrigatório em CPU.
- **Um `.ofx.bundle` por Suíte:** Identificadores OpenFX sob o namespace `br.com.bulldog.complements.*`.

## Suítes da Coleção (163 Plug-ins OpenFX 1.4 — Filtros, Transições e Media Generators)

A coleção conta atualmente com **163 plug-ins ativos** distribuídos nas **9 suítes** abaixo (cada uma empacotada em seu próprio `.ofx.bundle`), incluindo **6 Media Generators dedicados** (`OfxImageEffectContextGenerator`: `solid_canvas`, `test_bars`, `timecode_slate`, `noise_canvas`, `motion_grid`, `starfield_space`) e **27 plug-ins procedurais com duplo contexto (`Filter + Generator`)** utilizáveis tanto em *Video FX* quanto na aba *Media Generators*:

| Suíte | Crate | Bundle OpenFX | Plug-ins | Domínio |
| --- | --- | --- | :-: | --- |
| **Continuus** | `continuus` | `BulldogContinuus.ofx.bundle` | 22 | Acabamento, fusão temporal de quadros (*frame blend*), remoção temporal de flash, supressão de spill, pintura Kuwahara, desfoque por canal, mediana, difference matte, estilização, distorção, restauração, efeitos temporais, refinamento de matte e compositing multiuso |
| **Sapphirus** | `sapphirus` | `BulldogSapphirus.ofx.bundle` | 20 | Óptica de precisão, **Multi-Stage Glow** HDR em 4 oitavas com dispersão cromática, acabamento metálico/cromado, distorção térmica (*heat haze*), trilhas neon paramétricas, holofote 2.5D, solarização, streaks anamórficos, split diopter, glows HDR, bokeh poligonal, difusão mist, light sweep, pixel sort, lens flares e aberração cromática |
| **Dulcia Nitentia** | `dulcia_nitentia` | `BulldogDulciaNitentia.ofx.bundle` | 18 | Color grading, remoção de névoa aérea (*aerial dehaze*), perfis fotoquímicos, mixer RGB 3×3, janela de película 8/16/35mm, broadcast safe, separação quente/frio, LUTs `.cube`, denoise temporal, curvas tonais, halation, vinhetas e grão |
| **Caeruleus Nebulosus** | `caeruleus_nebulosus` | `BulldogCaeruleusNebulosus.ofx.bundle` | 25 | Utilitários de produção, **Media Generators** (`solid_canvas`, `test_bars`, `timecode_slate`), **Multi Stroke** multicamada/tracejado animado, animação de rota (`route_trace`), escopos de vídeo (Histograma/Waveform/Parade), contador HUD, ajuste rápido, reflexo de piso, callout, lower-third, gradientes, máscara de privacidade, guias broadcast, grade mosaico, mattes, split-screen, títulos e PiP |
| **3D Transitions** | `transitions_3d` | `BulldogTransitions3d.ofx.bundle` | 10 | Transições espaciais e geométricas 3D em perspectiva (`OfxImageEffectContextTransition`) |
| **TrackerMan** | `tracker_man` | `BulldogTrackerMan.ofx.bundle` | 11 | Rastreamento planar temporal (IC-LK), estabilizador temporal de câmera, correção de *rolling shutter* CMOS, remoção de fios (`wire_erase`), clone/spot healing (`clone_patch`), garbage matte poligonal de 8 pontos (`poly_matte`), *corner pin*, *clean plate* e deformação de malha |
| **Glass Brokers** | `glass_brokers` | `BulldogGlassBrokers.ofx.bundle` | 13 | Superfícies 3D (plano/cilindro/esfera/onda com iluminação especular), estilhaçamento 3D Voronoi em filtro (`shatter_burst`) e transição, facetas 3D, deslocamento cromático espectral, zoom refrativo cristalino, vidro fosco, extrusão 2.5D, warp polar, fraturas, refração e transições geométricas estilizadas |
| **Universum** | `universum` | `BulldogUniversum.ofx.bundle` | 31 | **Media Generators** (`noise_canvas`, `motion_grid`), **Camcorder VHS** (SP/LP/EP + OSD retrô), estilização retrô/analógica (hachura a lápis/carvão, film burn contínuo, fita magnética, película gasta, papel stop-motion, corrupção de codec, CRT, holograma, halftone, glitch), linhas de ação, HUDs, motion graphics e transições cinematográficas/editoriais |
| **Particulae Legales** | `particulae_legales` | `BulldogParticulaeLegales.ofx.bundle` | 13 | **Media Generator** (`starfield_space`) e sistemas determinísticos de partículas/malhas 3D procedurais (terreno/topografia 3D, brasas, fumaça, faíscas com colisão/ricochete, bokeh, névoa 2.5D, constelações, cáusticas, malha 3D e ondas luminosas) |

Consulte a lista completa de plug-ins implementados, contextos, comportamento de RoD/RoI, `IsIdentity` e identificadores OpenFX em [`CATALOG.md`](CATALOG.md).

## Experiência de Uso em Dois Níveis (Viewport OFX + Bulldog Studio)

- **Nível 1 — Interação Direta no Monitor do NLE (`OfxInteractSuiteV1`):** todos os plug-ins com parâmetros espaciais expõem gizmos arrastáveis diretamente no viewport de hosts OpenFX 1.4 compatíveis, sem abrir janela separada — incluindo pontos `Point2D`, deslocamentos relativos, anéis de raio, alças de ângulo/rotação, caixas redimensionáveis, linhas de piso/divisão e arraste de grupo inteiro (`GroupMove`). Suporta `Shift` (trava de eixo / snap de 15° / passos de 0.05), `Alt` (precisão fina 0.25× ou clique para resetar), tecla `R` para restaurar o handle sob o cursor e agrupamento de Undo (`paramEditBegin`/`paramEditEnd`).
- **Nível 2 — Janela Própria Nativa (`bulldog_studio`):** aplicativo desktop nativo em Rust (`winit` + `wgpu` + `egui`, sem Electron/webview) executado em **processo isolado** para nunca comprometer a estabilidade do NLE. Inclui navegador dos 163 plug-ins, construtor de cadeias multi-efeitos (`.bdstack` com *enable*, *solo* e reordenação), canvas interativo com os mesmos gizmos vetoriais e leitura de valores ao vivo junto ao handle, **zoom/pan no vídeo** (scroll, botão do meio ou `Espaço + arraste`), **divisor *Split A/B* arrastável diretamente sobre a prévia**, **HUD flutuante** (`Fit`/`50%`/`100%`/`200%`, guias de regra dos terços, áreas seguras broadcast e grade, atalhos de teclado), escopos de vídeo ao vivo, timeline e ponte de sessão IPC (`--session <arquivo>`).

```bash
# Abrir o Bulldog Studio standalone (construtor de Looks, Roto, Rotas, Títulos e Transições 3D)
cargo run --release -p bulldog_studio

# Abrir diretamente em um plug-in, sessão IPC ou verificar atualizações
cargo run --release -p bulldog_studio -- --plugin br.com.bulldog.complements.tracker_man.poly_matte
cargo run --release -p bulldog_studio -- --session caminho/para/sessao.bdsession
cargo run --release -p bulldog_studio -- --check-updates
```

## Matriz de Hosts e Plataformas

| Host / Ambiente | Plataforma | Status | Observações |
| --- | --- | --- | --- |
| **Neoveg (`--plugin-host serve-ofx`)** | Windows (`x86_64`) | Validado | 163/163 plug-ins nas 9 suítes (Filter, Transition, General multi-clip, Generator, String, PushButton e Temporal) |
| **Neoveg (`--plugin-host probe-ofx` via Docker)** | Linux (`x86_64`) | Validado | Carregamento e sondagem ABI de 163/163 plug-ins nos 9 `.ofx.bundle` via container Docker |
| **Natron 2.5** | Linux (`x86_64`) | Validado | Descoberta de 163/163 plug-ins nos 9 `.ofx.bundle` e renderizações reais (Filter, Generator, General e Transition) em host real |
| **Mock Host OpenFX 1.4 (`bulldog_ofx`)** | Windows (`x86_64`) & Linux (`x86_64`) | CI contínua | Ciclo de vida C ABI completo, entradas hostis, strides negativos e `OfxAbort` |
| **DaVinci Resolve** | Windows / Linux | Planejado | Validação de premult, RoD/RoI, transições e UI de `Point2D`/`Rgba` |
| **VEGAS Pro** | Windows | Planejado | Validação dos 9 `.ofx.bundle`, desempenho de playback e scrub rápido |
| **Natron 2.5** | Windows | Planejado | Validação de empacotamento nativo Windows |
| **macOS Universal (`arm64` + `x86_64`)** | macOS | Pausado | Build pausado na CI até disponibilidade de validação em host real macOS |

## Compilação, Testes e Empacotamento `.ofx.bundle`

Requer Rust 1.85+ (edição 2024).

```bash
# Verificações de qualidade
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Auditoria de catálogo, licenças SPDX e verificação de atualizações (opt-in via GitHub Releases)
cargo run -p bulldog_packager -- validate-catalog
cargo run -p bulldog_packager -- check-licenses
cargo run -p bulldog_packager -- check-updates

# Build release e empacotamento dos 9 bundles .ofx.bundle em dist/
cargo build --workspace --release
cargo run -p bulldog_packager -- package --profile release --out-dir dist

# Benchmark opcional CPU vs GPU (1080p e 4K)
cargo run --release -p bulldog_gpu --example bench_4k

# Validação OpenFX contra o host real Neoveg (Docker Linux e/ou executável Windows)
python3 scripts/test-neoveg-ofx.py --docker
python3 scripts/test-neoveg-ofx.py --host-exe <caminho/para/neoveg.exe> --dist-dir dist
```

### Instalação em Hosts OpenFX

Os pacotes de release (`.zip` e `.tar.xz`) já incluem os 9 bundles `.ofx.bundle` e scripts de instalação automática para o diretório padrão OpenFX do sistema operacional:

- **Windows (`.zip`):** execute `install-windows.cmd` (CMD) ou `install-windows.ps1` (PowerShell) — instala em `C:\Program Files\Common Files\OFX\Plugins\` (com suporte a diretório customizado)
- **Linux (`.tar.xz` / `.zip`):** execute `sudo ./install-linux.sh` — instala em `/usr/OFX/Plugins/` (com suporte a `--target-dir` e `--dry-run`)
- **macOS Universal (`arm64` + `x86_64`, `.tar.xz` / `.zip`):** execute `sudo ./install-macos.sh` — instala em `/Library/OFX/Plugins/` e limpa `com.apple.quarantine` (sem validação manual em host real macOS até o momento)

## Governança e Licença

- Regras de engenharia e sala limpa: [`AGENTS.md`](AGENTS.md)
- Guia prático de desenvolvimento: [`CLAUDE.md`](CLAUDE.md)
- Registro de atribuições e assets: [`ATTRIBUTION.md`](ATTRIBUTION.md)
- Licença: dual [`MIT`](LICENSE-MIT) OR [`Apache-2.0`](LICENSE-APACHE).
