clear
(
  guardian_url='https://raw.githubusercontent.com/Jpru20/edgeswarm-unified-node/1501b22362218fd4d8210180184109be1cdb86b8/research/guardian/macos_owner_preflight_v1/guardian_macos_owner_preflight.py'
  guardian_expected='8b6d6541b326603396766ecd469b228d95d6b8ec141a3829b0976ceb33291b20'
  guardian_python=''
  for guardian_candidate in "$(command -v python3 2>/dev/null)" /usr/bin/python3 /opt/homebrew/bin/python3 /usr/local/bin/python3; do
    if [ -x "$guardian_candidate" ] && "$guardian_candidate" -B -I -c 'import ctypes,sys; assert sys.platform == "darwin" and sys.version_info >= (3,8) and ctypes.sizeof(ctypes.c_void_p) == 8' >/dev/null 2>&1; then
      guardian_python="$guardian_candidate"
      break
    fi
  done
  if [ -z "$guardian_python" ]; then
    printf '%s\n' 'COMPATIBLE_MAC_PYTHON_NOT_FOUND; paste this result back.'
  elif /bin/mkdir -p "$HOME/swarm-guardian-research"; then
    guardian_dir="$(/usr/bin/mktemp -d "$HOME/swarm-guardian-research/mac_owner_download_XXXXXXXX")"
    if [ -n "$guardian_dir" ] && [ -d "$guardian_dir" ]; then
      guardian_file="$guardian_dir/guardian_macos_owner_preflight.py"
      if /usr/bin/curl -q --fail --location --silent --show-error --proto '=https' --proto-redir '=https' --connect-timeout 10 --max-time 60 \
          --output "$guardian_file" "$guardian_url"; then
        if [ "$(/usr/bin/shasum -a 256 "$guardian_file" | /usr/bin/awk '{print $1}')" = "$guardian_expected" ]; then
          printf 'SCRIPT_FILE=%s\n' "$guardian_file"
          "$guardian_python" -B -I "$guardian_file"
          printf 'PREFLIGHT_EXIT=%s\n' "$?"
        else
          printf '%s\n' 'PREFLIGHT_SOURCE_HASH_MISMATCH'
        fi
      else
        printf '%s\n' 'PREFLIGHT_DOWNLOAD_FAILED'
      fi
    fi
  fi
)
