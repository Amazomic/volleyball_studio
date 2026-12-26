# Volleyball Studio

**Local AI-powered volleyball match analysis and highlight editing.**

[Русский](README.ru.md) · [English docs](docs/en/README.md) · [Документация на русском](docs/ru/README.md) · [Setup](docs/RUST_DEPLOYMENT.md)

## About

Volleyball Studio breaks a match recording into rallies and marks each detected touch. Open a rally to see who received the serve, where the set went and how the attack ended. Use the same analysis to build a single player’s highlight reel or recap the whole match.

Studio runs on your computer and opens in a browser. It saves the analysis in your project and cuts highlights from the original footage, leaving the source files untouched.

## Match review

<img align="right" width="270" src="docs/images/studio-demo.gif" alt="Rally with touch labels, team-colored player boxes, poses and ball trajectory">

**Project and court.** Add one or more recordings, select a time range and mark the court boundaries and net. Reopen a saved analysis version at any time.

**Ball and players.** Follow the ball’s path, see player bounding boxes and body poses, and distinguish the two sides of the net by color. Toggle each overlay independently.

**Rallies and touches.** Jump to a rally on the timeline, loop it or step through it frame by frame. Filter serves, receptions, overhead passes, attacks and blocks. Sort rallies by duration or touch count and mark favorites.

**Roster and statistics.** ReID suggests matches between player tracks and roster photos. Confirm identities before reviewing an individual player’s actions. Open the report for the score and match statistics.

**3D ball flight.** Explore the experimental reconstruction from above, from the side or in a rotatable 3D view. Check uncertain touches and automatic estimates against the footage.

[Watch the rally in MP4 · 23.3 s](docs/images/studio-demo.mp4?raw=true) · [Attack frame](docs/images/studio-preview.png)

<br clear="both">

## Highlight editing

- **Quick Reel.** Add footage and music. Studio finds rallies and assembles a video automatically.
- **Highlights from saved analysis.** Pick favorites, top attacks, long rallies or one player’s touches. For example, collect every block by that player and include a few seconds around each contact.
- **Manual editing.** Set clip boundaries and order in Creative mode, add music and preview the selection before export. Keep the original aspect ratio or choose vertical 9:16 with ball tracking.

| [Analysis pipeline](docs/en/RUST_ARCHITECTURE.md) | [Player reel settings](docs/VOLLEY_STUDIO_UI.md) |
| --- | --- |
| [![Two phases of analysis](docs/images/studio-analysis-en.png)](docs/images/studio-analysis-en.png) | [![Player, touch, format and audio controls](docs/images/studio-montage-en.png)](docs/images/studio-montage-en.png) |

## How analysis works

Studio is written in Rust. VBallNet V4c locates the ball, RF-DETR Medium detects players and RTMPose-M Body7 estimates their poses. Studio stabilizes the ball path, identifies rally boundaries and attributes touches to players. With compatible settings, you can rerun post-processing without repeating GPU inference.

[Interface guide](docs/VOLLEY_STUDIO_UI.md) · [Demo media](docs/en/images/README.md) · [Code signing policy](docs/CODE_SIGNING_POLICY.md)
