#!/usr/bin/env bash
set -euo pipefail

initialize_paths(){
  local data_base cache_base
  data_base="${XDG_DATA_HOME:-$HOME/.local/share}"
  cache_base="${XDG_CACHE_HOME:-$HOME/.cache}"
  [[ "$data_base" == /* && "$cache_base" == /* ]] || return 1
  data_root="$(realpath -m -- "$data_base")/volleyball-studio"
  cache_root="$(realpath -m -- "$cache_base")/volleyball-studio"
  [[ "$data_root" != "$cache_root" && "$data_root/" != "$cache_root/"* && "$cache_root/" != "$data_root/"* ]] || return 1
  for dir in "$data_root" "$cache_root";do
    [[ ! -L "$dir" ]] || return 1
    if [[ -e "$dir" ]];then [[ -d "$dir" && -O "$dir" ]] || return 1;fi
  done
}
acquire_lock(){
  mkdir -p -- "$data_root"
  [[ ! -L "$data_root/launcher.lock" ]] || return 1
  exec 9>>"$data_root/launcher.lock"
  flock -n 9 || return 1
  [[ "$data_root/launcher.lock" -ef /proc/$$/fd/9 ]]
}
installed_processes(){
  local proc exe
  for proc in /proc/[0-9]*;do
    [[ -O "$proc" ]] || continue
    exe="$(readlink "$proc/exe" 2>/dev/null)" || continue
    case "$exe" in
      "$data_root/releases/"*/app/volley-app|"$data_root/releases/"*/app/volley-app\ \(deleted\))
        printf '%s\n' "${proc##*/}";;
    esac
  done
}
stop_studio(){
  local pid port exe actual status p
  local -a pids
  mapfile -t pids < <(installed_processes)
  (( ${#pids[@]} > 0 )) || return 0
  (( ${#pids[@]} == 1 )) || return 1
  [[ -f "$data_root/instance.json" && ! -L "$data_root/instance.json" ]] || return 1
  pid="$("$jq_cmd" -er '.pid|numbers' "$data_root/instance.json")" || return 1
  port="$("$jq_cmd" -er '.port|numbers' "$data_root/instance.json")" || return 1
  exe="$("$jq_cmd" -er '.exe|strings' "$data_root/instance.json")" || return 1
  [[ "$pid" =~ ^[0-9]+$ && "$pid" == "${pids[0]}" && "$port" =~ ^[0-9]{1,5}$ ]] || return 1
  (( port >= 8875 && port <= 8895 )) || return 1
  [[ "$exe" == "$data_root/releases/"*/app/volley-app ]] || return 1
  actual="$(readlink "/proc/$pid/exe" 2>/dev/null)" || return 1
  [[ "$actual" == "$exe" && "$(readlink "/proc/$pid/cwd" 2>/dev/null)" == "${exe%/*}" ]] || return 1
  status="$("$curl_cmd" --noproxy '*' -fsS --connect-timeout 2 --max-time 4 "http://127.0.0.1:$port/internal/rewrite-status")" || return 1
  "$jq_cmd" -e --argjson pid "$pid" '.pid==$pid and .shutdown_safe==true and (.active_jobs|type=="array" and length==0)' <<<"$status" >/dev/null || return 1
  [[ "$(readlink "/proc/$pid/exe" 2>/dev/null)" == "$exe" ]] || return 1
  kill -TERM "$pid" || return 1
  for _ in {1..100};do
    [[ -n "$(installed_processes)" ]] || return 0
    sleep .2
  done
  return 1
}
purge_package(){
  /usr/bin/pkexec /usr/bin/dpkg --purge volleyball-studio
}
cleanup_user_files(){
  local mode="$1" entry menu icon
  [[ "$mode" == keep || "$mode" == all ]] || return 1
  [[ ! -L "$cache_root" && ! -L "$data_root" ]] || return 1
  rm -rf --one-file-system -- "$cache_root" || return 1
  [[ ! -e "$cache_root" && ! -L "$cache_root" ]] || return 1
  if [[ "$mode" == all ]];then
    rm -rf --one-file-system -- "$data_root" || return 1
    [[ ! -e "$data_root" && ! -L "$data_root" ]] || return 1
  else
    (
      shopt -s dotglob nullglob
      for entry in "$data_root/"*;do
        [[ "$entry" == "$data_root/data" ]] && continue
        rm -rf --one-file-system -- "$entry" || exit 1
        [[ ! -e "$entry" && ! -L "$entry" ]] || exit 1
      done
      if [[ ! -e "$data_root/data" && ! -L "$data_root/data" ]];then rmdir -- "$data_root";fi
    ) || return 1
  fi
  menu="${XDG_DATA_HOME:-$HOME/.local/share}/applications/volleyball-studio.desktop"
  icon="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/256x256/apps/volleyball-studio.png"
  if [[ -f "$menu" && ! -L "$menu" ]] && grep -Fxq 'Name=Volleyball Studio' "$menu" &&
     grep -Fq "Exec=\"$data_root/releases/" "$menu" && grep -Fq '/start-studio"' "$menu";then
    rm -f -- "$menu" "$icon" || return 1
  fi
}
remove_installation(){
  stop_studio || return 20
  purge_package || return 21
  cleanup_user_files "$1" || return 22
}
main(){
  [[ "$(id -u)" != 0 ]] || { echo "Run the uninstaller as the desktop user.";return 1; }
  [[ "$#" == 0 ]] || return 2
  local title='Uninstall Volleyball Studio' question='Remove the application, downloaded models, libraries and caches. Choose what to do with projects.' keep='Keep projects and their data' all='Delete all project data permanently' mode result
  local busy='Studio is running a task or cannot be stopped safely. Finish or cancel the task, close Studio and try again.'
  local failed='Package removal was cancelled or failed. User data and caches have not been deleted.'
  local partial='The package was removed, but some user files could not be deleted. Check file permissions.'
  local done='Volleyball Studio and its caches have been removed.'
  if [[ "${LC_ALL:-${LC_MESSAGES:-${LANG:-}}}" == ru* ]];then
    title='Удалить Volleyball Studio'
    question='Будут удалены приложение, модели, библиотеки и кэш. Выберите, что делать с проектами.'
    keep='Сохранить проекты и их данные'
    all='Безвозвратно удалить все данные проектов'
    busy='Студия занята или не может быть безопасно завершена. Завершите или отмените задачу, закройте студию и повторите удаление.'
    failed='Удаление пакета отменено или завершилось ошибкой. Данные и кэш не удалены.'
    partial='Пакет удалён, но некоторые пользовательские файлы не удалось удалить. Проверьте права доступа.'
    done='Volleyball Studio и её кэш удалены.'
  fi
  initialize_paths || { /usr/bin/zenity --error --title="$title" --text="$partial";return 1; }
  curl_cmd=/usr/lib/volleyball-studio/tools/bin/curl
  jq_cmd=/usr/lib/volleyball-studio/tools/bin/jq
  mode="$(/usr/bin/zenity --list --radiolist --title="$title" --width=590 --height=260 \
    --text="$question" --column=Select --column=Mode --column=Action --hide-column=2 --print-column=2 \
    TRUE keep "$keep" FALSE all "$all")" || return 0
  [[ "$mode" == keep || "$mode" == all ]] || return 1
  acquire_lock || { /usr/bin/zenity --error --title="$title" --text="$busy";return 1; }
  if remove_installation "$mode";then
    /usr/bin/zenity --info --title="$title" --text="$done" || true
  else
    result=$?
    case "$result" in
      20) /usr/bin/zenity --error --title="$title" --text="$busy";;
      21) /usr/bin/zenity --error --title="$title" --text="$failed";;
      *) /usr/bin/zenity --error --title="$title" --text="$partial";;
    esac
    return "$result"
  fi
}
if [[ "${BASH_SOURCE[0]}" == "$0" ]];then main "$@";fi
