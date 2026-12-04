#!/usr/bin/env bash
set -euo pipefail
out="$(realpath -m "$1")"
mkdir -p "$out"
root="$HOME/snap/volleyball-studio/common/share/volleyball-studio"
url="http://127.0.0.1:$(jq -er .port "$root/instance.json")"
release="$(dirname "$(dirname "$(jq -er .exe "$root/instance.json")")")"
http(){ curl --noproxy '*' -fsS --max-time 180 "$@"; }
post(){ local endpoint="$1";shift;http -H 'Content-Type: application/json' --data "$1" "$url$endpoint"; }
pid="$(jq -er .pid "$root/instance.json")"
[[ "$(cat "/proc/$pid/attr/current")" == "snap.volleyball-studio.volleyball-studio (enforce)" ]]
http "$url/api/projects" | jq -e '.projects|length==0' >/dev/null
source="$root/data/uploads/project_sources/snap-smoke-fixture.mp4"
[[ ! -e "$source" ]]
mkdir -p "$(dirname "$source")"
"$release/tools/bin/ffmpeg" -hide_banner -loglevel error -nostdin -y -f lavfi -i testsrc2=size=1280x720:rate=30 -f lavfi -i sine=frequency=440:sample_rate=48000 -t 6 -c:v libx264 -pix_fmt yuv420p -c:a aac "$source"
hash="$(sha256sum "$source"|cut -d' ' -f1)"
project="$(post /api/project-create '{"name":"Snap packaging synthetic smoke","videos":["snap-smoke-fixture.mp4"]}' | jq -er .project.id)"
echo "Created isolated synthetic project $project"
for model in ball players;do
  result="$(post /api/inference/native/clip-preview "$(jq -nc --arg project "$project" --arg model "$model" '{project_id:$project,video:"snap-smoke-fixture.mp4",first_frame:0,model:$model,device:"cuda"}')")"
  printf '%s\n' "$result" >"$out/inference-$model.json"
  jq -e '.inferred_frames==9' <<<"$result" >/dev/null
  echo "PASS strict Snap CUDA $model, nine actual inferred frames"
done
job="$(post /api/montage/native/start "$(jq -nc --arg project "$project" '{project_id:$project,clips:[{video:"snap-smoke-fixture.mp4",start_frame:0,end_frame:89,analysis_offset_sec:0}],encoder:"cpu",layout:"vertical"}')")"
job="$(jq -er .job_id <<<"$job")"
for i in $(seq 1 180);do
  status="$(http "$url/api/montage/native/status")"
  case "$(jq -r .state <<<"$status")" in complete) break;; failed|cancelled) echo "$status" >&2;exit 1;;esac
  sleep 1
done
jq -e --arg job "$job" '.state=="complete" and .id==$job' <<<"$status" >/dev/null
media="$(jq -er .media_url <<<"$status")"
http "$url$media" >"$out/montage.mp4"
"$release/tools/bin/ffmpeg" -hide_banner -loglevel error -i "$out/montage.mp4" -f null -
[[ "$(sha256sum "$source"|cut -d' ' -f1)" == "$hash" ]]
echo "PASS strict Snap montage export and decode; source unchanged"
http "$url/internal/rewrite-status" | jq '{pid,shutdown_safe,active_jobs}'
