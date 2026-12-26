# Нативные инструменты Rust для измерений и обслуживания

Команды выполняются из корня репозитория. Бенчмарки собираются в режиме release. Все пути к видео и выходным данным задаются явно и должны указывать на тестовые данные за пределами рабочих каталогов проектов и результатов. Для CUDA-бенчмарков задайте `ORT_DYLIB_PATH` абсолютным путём к нативной библиотеке ONNX Runtime и обеспечьте доступность её CUDA-зависимостей на нативной платформе. FFmpeg и FFprobe должны быть доступны через PATH. Необязательный параметр `--models` выбирает внешний каталог моделей; по умолчанию используется каталог `models/` репозитория.

## Бенчмарки детекторов и поз

Три экспериментальных сравнения моделей используют общий код `rust/volley-inference/examples/benchmark_models.rs` и `benchmark_support/mod.rs`. Они не изменяют рабочий детектор или конвейер анализа.

- Сравнение RTMDet-Nano и RF-DETR Medium в нативном разрешении с общей RTMPose-M на исходнике не менее 1920×1080. По умолчанию: 200 кадров, шаг 12, полный кадр и шесть перекрывающихся областей. Параметр `--tile-mode single` включает одну область. Результат: два размеченных MP4 и `results.json`.
- Сравнение точек позы: исходник 1920×1080 при 60 fps, четыре области RTMDet против одной области RF-DETR; общая RTMPose-M, пороги уверенности 0.20/0.36/0.50, восемь уверенных суставов и обязательные признаки корпуса. По умолчанию обрабатывается каждый кадр; параметры `--frames` или `--sample-stride` ограничивают эксперимент, `--no-video` отключает экспорт видео. Результат: `metrics.json` и необязательные размеченные MP4.
- Сравнение моделей позы: этап `detect` однократно создаёт `shared_detections.json`; этапы `rtmpose`, `rtmpose_l384` и `vitpose` используют одни и те же предложения детектора, исходник и начальный кадр. По умолчанию CUDA, 300 кадров, начальный кадр 0; `--device cpu` явно выбирает CPU, `--frames 0` означает весь оставшийся исходник. Каждый этап позы записывает размеченный MP4 и отчёт JSON. Для альтернативных моделей укажите внешние пути к весам.

```powershell
cargo run --manifest-path rust/Cargo.toml -p volley-inference --release --example benchmark_models -- native-resolution --source <video> --out <dir> --rtmdet <nano.onnx>
cargo run --manifest-path rust/Cargo.toml -p volley-inference --release --example benchmark_models -- detector-pose-points --source <video> --out <dir> --rtmdet <nano.onnx> --frames 200 --no-video
cargo run --manifest-path rust/Cargo.toml -p volley-inference --release --example benchmark_models -- pose-models --stage detect --source <video> --out <dir>
cargo run --manifest-path rust/Cargo.toml -p volley-inference --release --example benchmark_models -- pose-models --stage rtmpose --source <video> --out <dir>
cargo run --manifest-path rust/Cargo.toml -p volley-inference --release --example benchmark_models -- pose-models --stage rtmpose_l384 --source <video> --out <dir> --rtmpose-l384 <model.onnx>
cargo run --manifest-path rust/Cargo.toml -p volley-inference --release --example benchmark_models -- pose-models --stage vitpose --source <video> --out <dir> --vitpose <model.onnx>
```

Для всех GPU-сравнений необходимы соответствующие реальные веса; при их отсутствии выдаётся явная ошибка. Декодирование и кодирование FFmpeg и билинейная выборка по центрам пикселей на Rust заменяют OpenCV. Измерения времени и визуализация не побитово идентичны историческим отчётам OpenCV. Покрытие суставов нельзя считать точностью или mAP, а время нельзя сравнивать между разными реализациями без нового контролируемого измерения.

## Инструменты CPU

```powershell
cargo run --manifest-path rust/Cargo.toml -p volley-core --release --example benchmark_interpolation_quality -- <folder>
cargo run --manifest-path rust/Cargo.toml -p volley-core --release --example audit_native_touch_refs -- <tracked.jsonl> <touch.jsonl>
cargo run --manifest-path rust/Cargo.toml -p volley-core --release --example prune_stale_quick_reel_uploads -- --root <sandbox>/quick_reels --expected-latest-id <id>
```

Проверка качества интерполяции читает `stride_1.jsonl`, `stride_2.jsonl`, `stride_5.jsonl` и `stride_10.jsonl`, проверяет идентичность наблюдений детектора на выбранных кадрах и записывает `quality.json`. Это отдельное воспроизведение исторического бенчмарка, а не вторая реализация рабочей интерполяции.

Аудит касаний потоково читает JSONL, сообщает SHA-256 исходных данных и нарушения, завершаясь с ненулевым кодом при нарушении порядка кадров, отсутствующем треке или мяче. Неустановленная принадлежность касания игроку указывается отдельно. Аудит никогда не изменяет данные наблюдений.

Обслуживание Quick Reel по умолчанию только показывает план; добавляйте `--apply` лишь для намеренного удаления. Область действия ограничена каноническим изолированным каталогом `~/.cache/volley-rust-sandbox/quick_reels` и явно указанным идентификатором текущего запуска. Инструмент проверяет метаданные, исключает текущие источники и ссылки/точки повторной обработки и перепроверяет каждый кандидат перед удалением. Оригиналы и кэш подготовки видео не удаляются. Не запускайте инструмент одновременно с операциями изменения Quick Reel. Тесты используют только временные каталоги.

## Целевые тесты

```powershell
cargo test --manifest-path rust/Cargo.toml -p volley-inference --example benchmark_models --offline --locked
cargo test --manifest-path rust/Cargo.toml -p volley-core --example benchmark_interpolation_quality --example audit_native_touch_refs --example prune_stale_quick_reel_uploads --offline --locked
```
