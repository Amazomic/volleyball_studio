# Проверка качества анализа и монтажа

В репозитории нет публичного полного датасета с независимой разметкой матчей. Синтетические тесты проверяют математику и контракты, а не точность модели на реальном видео. Если измерения нет, результат — NOT MEASURED, а не нулевая ошибка.

## Доступный инструментарий

[benchmark_rust_parity_84.mjs](../../scripts/ci/benchmark_rust_parity_84.mjs) — строгий оценщик Python/Rust на одном исходнике с независимой человеческой разметкой. Он считает Touch precision/recall/F1 с допуском 0,15 с, границы розыгрышей через IoU и глобальный IDF1 по рамкам. Для приёмки он также требует сопоставимые настройки, происхождение результатов, измерения ресурсов и внешние проверки.

Проверка математики оценщика без реального матча:

~~~sh
node scripts/ci/test_rust_parity_84.mjs
~~~

Результат этого теста не является измерением точности Studio.

Команда для подготовленного реального набора свидетельств:

~~~sh
node scripts/ci/benchmark_rust_parity_84.mjs --evidence /private/parity-evidence.json --source /private/exact-source.mp4 --out /private/parity-report.json
~~~

В evidence требуется существующая схема volley-parity-evidence/1: asset с SHA/FPS/исходным диапазоном, truth с kind=human_independent, разметкой touches/rallies/tracks и её SHA, runs.python/runs.rust с фактическими результатами, профилями и телеметрией, external со свидетельствами проверок. Точный контракт задают evaluate() и его тесты в ссылках выше. Отдельные упрощённые before.json/after.json не являются входом этой команды.

Ненулевой код означает ошибку или NO-GO; читай reasons, не ослабляй требования для зелёного результата. Исторические [свидетельства](../RUST_BENCHMARK_84_EVIDENCE.json) содержат truth=null и недоступные прогоны: их нельзя выдавать за пригодную независимую разметку. [Отчёт этапа 84](../RUST_BENCHMARK_84.md) — датированный исторический результат, а не диагноз текущего окружения.

## Новое сравнение Rust/Rust

Универсального актуального CLI quality_eval.py в этой ветке нет. Прежние Python-команды и схема volley-quality-annotations/1 не являются поддерживаемым измерителем. Оценщик этапа 84 предназначен для Python/Rust: не подменяй одну сторону Rust-прогоном, чтобы объявить приёмку.

Для конкретного улучшения сначала определи сопоставимые Rust-версии, один исходник и диапазон, независимую разметку, версии моделей, параметры и список метрик. Можно повторно использовать пригодные математические функции оценщика, но отдельный воспроизводимый Rust/Rust-отчёт и недостающие метрики требуют явно описанного контракта. До его реализации отмечай пробел и не заявляй полный бенчмарк.

Разметка хранится вне публичного Git без персональных фото и имён. Нужны реальные касания, границы розыгрышей и, для проверки идентичности, независимые покадровые связи людей с рамками. Выход модели не используется как эталон самого себя.

## Изменение CPU-настроек

Действующие значения и схемы находятся в Rust: GpuProfile/PostProfile в [studio_pipeline.rs](../../rust/volley-app/src/studio_pipeline.rs), TrackingOptions в [tracker.rs](../../rust/volley-core/src/tracker.rs), TouchSettings в [touch_pipeline.rs](../../rust/volley-core/src/touch_pipeline.rs), RallySettings в [rally_reconstruction.rs](../../rust/volley-core/src/rally_reconstruction.rs). Для конкретного запуска проверяй сохранённый профиль, а не только defaults в коде.

Удалённый scripts/volleyball_ui/static/cpu-defaults.json не управляет Rust Studio; старые ревизии описывают исторический Python-профиль. Изменение CPU-интерпретации использует сохранённые GPU evidence, когда наблюдений достаточно, и создаёт отдельную версию без перезаписи исходных данных.

При оценке сравнивать одинаковые размеченные эпизоды до/после: ошибки касаний, ID switches/ложные объединения, границы розыгрышей и попадание нужного спортсмена в монтаж. Совпадение общего числа касаний не доказывает правильность каждого контакта. Для типов действий и монтажа фиксировать отдельно неизвестные/непроверенные показатели.

Полная матрица требований: [AGENT_IMPROVEMENT_CHECKLIST.md](../AGENT_IMPROVEMENT_CHECKLIST.md). Локальные регрессии: [TESTING.md](../TESTING.md). Просмотр итогового видео дополняет численные проверки, особенно при окклюзиях, смене ID и полёте мяча рядом с игроком без контакта.

## Диагностика отфильтрованных Track ID

Начиная с версии bytetrack_rally_pose_gap_v32_diagnostics, в stable_frames.jsonl
и tracked_frames.jsonl сохраняется массив filtered_track_diagnostics.
Старые результаты не дополняются задним числом.

Быстрое чтение конкретного кадра через существующий локальный API:

```text
GET /api/cpu/native/rallies/overlays?project_id=<project>&rally_run_id=<run>&start_frame=<frame>&count=1&raw=true
```

Смотри frames[0].raw.filtered_track_diagnostics. null означает отсутствие
сохранённых записей на кадре (для старых версий детализация недоступна).
Записи содержат stage, reason, source_track_id, score, bbox_xyxy_norm.
Причины: insufficient_track_observations (число наблюдений и минимум),
stationary_net_post, never_inside_court; также фиксируются объединения рамок
и подавление низкоуверенных наблюдений внутри окклюзии.

При no_roster_assignment сохраняются направление прохода, seed_offset,
candidates с candidate_track_id, candidate_source_track_id, gap_frames,
last_matched_offset, last_measured_bbox_xyxy_norm, association_score,
association_rejection, continuation_cost и occupied_by_source_track_id.
Коды причины включают player_gap_exceeds_limit (previously different_source_gap_exceeds_120),
observed_distance_exceeds_limit (formerly predicted_distance_exceeds_limit), box_width_ratio_exceeds_limit,
invalid_box_size, association_score_too_low, slot_already_assigned,
assignment_not_selected. Оба offset прибавляются к rally_roster_window
для получения индекса кадра анализа.

В `direct_rally_roster_v39` сопоставление опирается на измеренные рамки без
экстраполяции скорости. После двух проходов по розыгрышу фрагменты ID
сопоставляются по реальным наблюдениям до и после разрыва, включая возврат
с того же края кадра. Объединение выполняется до интерполяции; совместные
несовместимые наблюдения и неоднозначные кандидаты не объединяются.
Лимит разрыва задаётся тем же `max_gap_frames`; состав не ограничен числом игроков.

В `direct_rally_roster_v40` кратковременные раздельные рамки на границе
кадра не считаются свидетельством двух игроков, если наблюдения с обеих
сторон перехода подтверждают общую полную рамку. Связь устанавливается
при финализации состава всего розыгрыша до интерполяции, без прогноза
движения и без фиксированного размера состава. Независимые одновременные
наблюдения и неоднозначные связи не объединяются.

С версии bytetrack_rally_pose_gap_v33_short_anchors короткие треки сохраняются
до сопоставления с составом розыгрыша. Восстановленная рамка сохраняет
реальные координаты и measurement_source, а recovered_short_track_id
указывает исходный ID. Непривязанные рамки по-прежнему диагностируются;
причины short_observation_not_associated, short_observation_ambiguous_assignment,
short_observation_overlaps_assigned_box и short_observation_not_in_seed_roster.
Количество отброшенных коротких рамок не включает восстановленные наблюдения;
число удалённых самостоятельных коротких ID включает их исходные ID.

Начиная с v34_shared_gap, причина player_gap_exceeds_limit содержит gap_frames и max_gap_frames. Восстановление ID и интерполяция используют один проверенный параметр settings.max_gap_frames.

### Direct rally association (v35)

For `player_association: direct_rally_roster_v1`, raw detector observations have no preliminary track ID. Roster diagnostics identify them by `observation_key` and `query_index`; candidate entries use `candidate_track_id`, `last_observation_key` and `occupied_by_observation_key`. The chosen anchor is `rally_roster_seed_frame`; relative offsets refer to `rally_roster_window`. Legacy source-track fields remain readable in older results and autonomous replay. The `short_observation_*` diagnostics now describe weak raw observations, not a separately created short track.
