# Volleyball Studio

[Русский](README.ru.md) · **[English docs](docs/en/README.md)** · [Документация на русском](docs/ru/README.md) · [Setup](docs/RUST_DEPLOYMENT.md)

Review a volleyball match rally by rally and cut highlights from the original footage. Studio runs locally and opens in your browser.

![An annotated rally followed by the analysis pipeline and player reel settings](docs/images/studio-demo.gif)

[15-second demo (MP4)](docs/images/studio-demo.mp4?raw=true) · [About the demo](docs/en/images/README.md)

## From match footage to highlights

- **Analyze.** Add one or more videos, select a time range and mark the court and net. Studio tracks the ball, players and body poses, then identifies serves, touches and rallies. Reuse saved GPU results when reprocessing a match.
- **Review.** Jump between rallies, toggle ball paths and skeletons, check touch types and mark favorites. Explore the experimental ball flight reconstruction from above, from the side or in 3D.
- **Players and reports.** Compare ReID suggestions with player photos, confirm identities and review the score and statistics. Automated estimates can be wrong.
- **Edit.** Pick the best attacks, long rallies or one player’s touches. Arrange clips, add music and export in the original aspect ratio or in vertical 9:16 with ball tracking.
- **Quick Reel.** Add footage and music to let Studio find rallies and assemble a clip automatically.

| [Two phases of analysis](docs/en/RUST_ARCHITECTURE.md) | [Player reel settings](docs/VOLLEY_STUDIO_UI.md) |
| --- | --- |
| [![Analysis and post-processing stages](docs/images/studio-analysis-en.png)](docs/images/studio-analysis-en.png) | [![Player, touch, format and audio controls](docs/images/studio-montage-en.png)](docs/images/studio-montage-en.png) |

[Code signing policy](docs/CODE_SIGNING_POLICY.md)
