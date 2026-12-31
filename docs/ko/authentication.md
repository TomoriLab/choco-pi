# 인증

[English](../en/authentication.md)

Pi 세션에서 `/login`으로 모델 공급자에 로그인합니다.

```text
/login openai
/login anthropic
/login synthetic
/login xai
/login google
/login google-ai-ultra
```

Pi는 인증 정보를 저장소 밖에 보관합니다. 인증 정보가 담긴 파일을 Git에 복사하지 마세요.

Pi에는 Anthropic, OpenAI, xAI, Google 로그인이 내장되어 있으며, Google 로그인에는 [Google AI Ultra 요금제](#google-ai-ultra-요금제)도 포함됩니다. choco-pi는 여기에 Synthetic 공급자를 더하고, [`apex-provider.json`](../../profile/extensions/apex-provider.json) 설정에 따라 Callstack Apex 모델을 찾습니다. choco-pi의 Google Antigravity 공급자는 [비활성화되었습니다](#google-antigravity-비활성화됨).

`/login openai`는 Pi의 "Sign in with ChatGPT" 로그인으로, `openai` 공급자(api.openai.com)에 연결됩니다. 예전 `openai-codex` 공급자(chatgpt.com 백엔드)도 원하면 `/login openai-codex`로 로그인해 계속 쓸 수 있습니다. `openai`로 로그인하면 다음 기능이 제한됩니다.

- Fast 모드를 켜도 오류는 나지 않지만 아무 효과가 없으며, 요청에도 포함되지 않습니다.
- Daybreak은 쓸 수 없습니다.
- 서버 측 compaction은 시도하지 않고, 대신 로컬 compaction을 실행합니다.
- 네이티브 `web_run` 검색은 쓸 수 없으므로 웹 검색은 `choco-pi-web-search`를 거칩니다.
- `imagegen`과 `view_image`는 `openai` 인증 정보를 찾아 쓰지만, 둘 다 실제 서비스에서는 아직 검증하지 않았습니다.

Pi에 내장된 `xai` 공급자(Grok)는 `/login xai`로 SuperGrok 또는 X Premium 구독 계정에 로그인하거나, `XAI_API_KEY` 환경 변수에서 키를 읽습니다. Fast 모드는 api.x.ai의 `xai/grok-4.7`에만 적용됩니다.

## Google AI Ultra 요금제

Pi 1.9에는 Google AI Ultra 요금제 로그인이 내장되어 있으며, 이 요금제는 `google-ai-ultra` 공급자로 씁니다. `/login google-ai-ultra`를 실행하거나, `/login`에서 **Sign in with an account**와 **Google AI Ultra plan**을 차례로 고르세요. 브라우저에서 이 요금제를 쓰는 Google 계정으로 진행해 접근을 허용한 뒤, `/model`로 모델을 고르면 됩니다.

- 모델: Gemini 4 Hydrogen, Gemini 4 Neon, Gemini 4 Carbon, Gemini 3.5 Flash-Lite(`google-ai-ultra/gemini-4-hydrogen`, `google-ai-ultra/gemini-4-neon`, `google-ai-ultra/gemini-4-carbon`, `google-ai-ultra/gemini-3.5-flash-lite`).
- 요금제에는 Pi에서 쓰는 Gemini 모델의 월간 사용량이 포함되며, 네 모델이 이 사용량을 함께 씁니다. 다 쓰면 Pi가 멈추고 Google의 메시지를 보여 주며, Google이 초기화 시각을 보내면 그 시각도 함께 표시합니다.
- Google은 로그인 후 7일이 지나면 로그인을 끝냅니다. 그러면 Pi가 `/login`을 다시 실행하라고 안내합니다.
- 이 요금제로 보내는 요청에는 Google의 [무료 서비스 약관(Unpaid Services)](https://ai.google.dev/gemini-api/terms#unpaid-services)이 적용됩니다. Google이 프롬프트와 응답을 기록하고 검토할 수 있습니다.
- choco-pi의 Gemini 4 모델 지침은 `google-ai-ultra`와 `google` 양쪽의 Hydrogen, Neon, Carbon에 적용됩니다.

Gemini API 키를 쓰려면 `/login`의 API 키 목록에서 **Google**을 고르거나(`/login google`), `GEMINI_API_KEY`를 설정하세요. 이 요청은 Pi에 내장된 `google` 공급자를 거치며, 요금은 그 키로 청구됩니다.

## Google Antigravity (비활성화됨)

choco-pi는 더 이상 Google Antigravity 공급자를 불러오지 않습니다. Google은 Antigravity를 서드파티 하니스에 공식적으로 열지 않았고, 서드파티 하니스로 쓰면 Google 계정이 정지될 위험이 있습니다. 소스는 Google이 이런 하니스를 허용할 때까지 [`packages/choco-pi-provider-google-antigravity`](../../packages/choco-pi-provider-google-antigravity)에 비활성 상태로 남겨 둡니다.

이 공급자가 빠지면서 `google`은 다시 Pi에 내장된 Gemini API 키용 공급자가 되었습니다. 웹 검색의 `google` 계열도 [비활성화되었고](web-search.md#google-검색-비활성화됨), `/usage`에는 Google 행이 더 이상 나타나지 않습니다. 다시 설치하는 명령(`pnpm install:profile`, `choco-pi self setup`, `choco-pi self update`)은 `settings.json`의 `packages`에서 이 패키지를 지우고 그 경로를 `removed retired package:`로 출력합니다. 이후 choco-pi를 다시 시작하세요.

Google Antigravity로 로그인했다면 다음과 같이 정리하세요.

1. `/logout`을 실행하고 **Google**을 고르세요. 이전 로그인은 `google` 공급자에 그대로 저장되어 있어 Pi의 Gemini API 키용 공급자를 막습니다. 이 로그인을 지울 때까지 choco-pi는 세션을 시작할 때 다음 경고를 보여 줍니다.

   ```text
   Google Antigravity is disabled in choco-pi. Its leftover Google sign-in blocks the Gemini API provider: run /logout and select Google, then set GEMINI_API_KEY or run /login google with an API key.
   ```

2. [Google AI Ultra 요금제](#google-ai-ultra-요금제)로 로그인하거나, 위 설명대로 Gemini API 키를 설정하세요.
3. `<에이전트 디렉터리>/google-antigravity.json`이나 `CHOCO_PI_ANTIGRAVITY_*` 환경 변수를 설정해 두었다면 지우세요. choco-pi는 더 이상 이 값을 읽지 않습니다.

## Linux 시스템 키링

Linux 독립 실행형 `choco-pi`는 [Secret Service](https://specifications.freedesktop.org/secret-service/latest-single/)를 사용합니다. Debian에서는 `libsecret-tools`의 [`/usr/bin/secret-tool`](https://manpages.debian.org/unstable/libsecret-tools/secret-tool.1.en.html)을 설치하고 GNOME Keyring이나 Secret Service를 지원하는 KWallet의 잠금을 해제하세요. 항목이 없어진 경우에는 `/usr/bin/busctl`로 [잠긴 항목까지 조회](https://specifications.freedesktop.org/secret-service/latest/lookup-attributes.html)해 부재를 확인합니다. 확인할 수 없으면 기존 참조를 유지합니다.

### GNOME Keyring과 KDE KWallet

`choco-pi auth keyring-status`로 현재 세션에서 `org.freedesktop.secrets`를 제공하는 서비스를 확인하세요. GNOME Keyring의 `gnome-keyring-daemon`과 [KDE KWallet](https://github.com/KDE/kwallet/blob/master/README.md)의 `ksecretd`를 구분합니다. 이 명령은 키링을 시작하거나 잠금을 해제하지 않으며 인증 정보도 읽지 않습니다.

두 패키지가 함께 설치돼 있어도 한 번에 현재 세션의 서비스 하나만 사용합니다. KDE에서 GNOME Keyring이 표시될 수도 있습니다. 데스크톱을 바꿔도 키가 다른 키링으로 자동 복사되지는 않습니다. KDE에서는 Secret Service를 제공하는 KWallet이 필요합니다.

### 처음 실행할 때

이전 버전의 세션을 종료하세요. 새 실행기는 `auth.json`에 있는 공급자 인증 정보와 Figma 토큰을 키링에 저장하고 다시 읽어 확인한 후, 파일에는 유형과 참조만 남깁니다. `auth.json`이 없는 구형 프로필에서는 `oauth.json`과 `settings.json`의 `apiKeys`도 이전합니다. 같은 공급자에 두 값이 있으면 Pi의 우선순위에 따라 OAuth를 사용합니다. 기존 인증 목록이 있으면 로그아웃한 계정이 복원되지 않도록 구형 파일을 자동으로 가져오지 않습니다.

- 갱신된 값을 저장한 뒤 이전 항목 삭제가 실패하면 비밀값을 제외한 식별자만 `*.keyring-cleanup.json`에 기록합니다. 잠금을 풀고 다시 실행하거나 해당 검색 키 저장·삭제를 재시도하세요. 키링 항목이 실제로 없어졌다면 다시 로그인할 수 있습니다.
- 내장 MCP의 동기식 저장소는 `mcp-auth.json`에 AES-256-GCM 암호문과 키 식별자를 두고, 프로필별 암호화 키는 키링에 보관합니다. `--no-mcp`나 모델 목록 조회에는 MCP 키를 요청하지 않습니다. 다른 세션에서 처음 로그인한 뒤 재시작 안내가 나오면 실행 중인 세션을 다시 여세요.
- 웹 검색 확장은 OpenAI, Exa, Kagi, Datalab 키를 이전합니다. 별도 브라우저 확장의 Brave·Exa 키는 `web-search set-key --stdin`으로 다시 저장할 때 옮깁니다.
- 화면 제어 헬퍼는 포털 권한을 복구할 때 토큰을 이전합니다. 저장할 수 없으면 새 토큰은 세션 메모리에만 남습니다. `/computer-use portal reset`으로 초기화할 수 있습니다.

### 직접 관리하는 설정

`choco-pi auth migrate-keyring`은 현재 프로필의 `models.json`과 `mcp.json`을 처리합니다. 신뢰하는 프로젝트의 `.pi` 폴더는 해당 프로젝트에서 `--project`를 명시했을 때만 처리합니다. 이 옵션은 Pi가 읽는 설정 경로를 바꾸지 않습니다.

```sh
choco-pi auth migrate-keyring
choco-pi auth migrate-keyring --project
```

이전 대상은 API 키, 인증 헤더, OAuth 클라이언트 시크릿, stdio MCP의 `env`에서 `_TOKEN`, `_API_KEY`, `_PASSWORD` 등으로 식별할 수 있는 값입니다. 임의의 이름을 붙인 비밀값은 직접 확인하세요. 기존 환경 변수와 명령 참조는 유지하며, 리터럴은 Pi의 `!command` 조회 참조로 바꿉니다. 링크 파일은 교체하지 않습니다. 파일별로 처리하므로 두 번째 파일이 실패해도 첫 번째 이전은 유지됩니다.

설정을 수정한 뒤 `choco-pi auth migrate-keyring --list-unused`로 해당 범위에서 참조하지 않는 이전 항목을 확인하세요. 다른 폴더에 참조를 복사하지 않았는지 확인한 다음 `choco-pi auth migrate-keyring --remove-unused <UUID>`로 한 건씩 삭제할 수 있습니다. 프로젝트 설정에는 두 명령 모두 `--project`를 붙이세요.

프로필을 이동하거나 키링을 초기화하면 다시 로그인해야 할 수 있습니다. 일반 `pi`나 이전 실행기와 프로필을 공유하지 마세요. 기존 백업과 `.migrated` 파일은 변경하지 않습니다. 검증하지 않은 Pi 버전에서는 인증 파일을 변경하기 전에 시작을 중단합니다.
