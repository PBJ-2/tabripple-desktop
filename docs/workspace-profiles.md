# 작업공간이 쓰는 사용자의 크롬 프로필

기준일: 2026-11-26(2차 검수 반영). CEF 156.0.26(Chromium 156.0.8078.88, 크롬 런타임). 코드: `agent/src/profiles.rs`, `agent/src/agent.rs`(`create_profile_window_tab`·`create_default_window_tab`·`app_window_tab`·`check_profile_context`·`profile_gone`),
`app/src/profiles.rs`, `app/src/hidden_ws.rs`(`give_user_a_window_instead`), `agent/src/wspersist.rs`(`restore_workspace`), 크로미움 패치 `scripts/patches/chromium/0002-omit-agent-windows-from-session-restore.patch`(아직 빌드하지 않음, 3절).

ego-lite처럼 에이전트 작업공간이 **사용자의 크롬 프로필 하나를 골라** 쓴다. 프로필은 사용자의 것이다: 사용자가 브라우저의 프로필 메뉴(도구 막대의 프로필 단추 → 프로필 추가)로
만들고 이름을 바꾸고 지운다. 에이전트·스킬은 프로필을 만들거나 지우지 않는다. 예: 사용자가 만든 프로필 "Work"로 작업공간 `work`를 열면 그 작업공간은 늘 그 프로필의
쿠키·localStorage·IndexedDB·캐시·저장한 비밀번호·자동 완성·사이트 권한을 쓴다. 한 번 로그인하면(필요하면 `handoff`로 사용자가) 다음 실행에도 로그인돼 있다.

```
tabripple profiles
tabripple workspace create work --profile Work
tabripple open https://cms.example.com/ --workspace work --profile "Profile 1"
```

MCP 도구: `profiles`(목록), `workspace_create`·`open`의 `profile`. 지우기 도구는 없다(2026-11-25 이전의 `profile_delete`·`tabripple profile delete`·`ai-profile-<이름>` 폴더는 없앴다).

## 1. 목록과 고르기 (`agent/src/profiles.rs`)

- 프로필은 크로미움 사용자 데이터 폴더(`root_cache_path` = `~/Library/Application Support/TabRipple Desktop`) 바로 아래의 `Default`, `Profile 1`, `Profile 2`…이고,
  목록은 그 폴더의 `Local State` → `profile.info_cache`(폴더 이름 → {name, …})다(`from_info_cache`: 숨김 `is_omitted`·임시 `is_ephemeral` 항목과 폴더 이름으로 쓸 수 없는 열쇠는 뺀다,
  `Default` 먼저 그다음 번호순).
- 목록을 읽는 길(`Agent::user_profiles`): 앱이 있으면 앱이 UI 스레드에서 전역 설정의 살아 있는 `profile.info_cache`를 읽어 준다(`TabHost::user_profiles` →
  `app/src/profiles.rs::list_user_profiles`). 크롬은 `Local State`를 몇 초 늦게 쓰므로 사용자가 방금 추가한 프로필도 보이게 하려는 것이다. 앱이 없거나 답하지 않으면(3초)
  파일을 읽는다(`read_local_state`). 둘 다 안 되면 `unavailable`: 사용자 프로필로 물러서지 않는다.
- 고르기(`find`): ① 폴더 이름과 꼭 같으면 그 프로필(폴더 이름은 겹치지 않는다) ② 아니면 표시 이름과 꼭 같은 프로필(한국어 이름도 그대로, 대소문자·공백도 꼭 같아야 한다).
  없으면 `invalid`로 사용자의 프로필들(`Work (Profile 1)`)을 알려 주고 프로필은 사용자가 프로필 단추로 만든다고 말한다. 표시 이름이 같은 프로필이 둘 이상이면 폴더 이름을 쓰라고 거절한다.
  ①을 먼저 보는 까닭: 다른 프로필의 표시 이름이 `Profile 2`처럼 폴더 이름과 같아도 폴더 이름으로는 늘 하나로 고를 수 있어야 한다.
- 기본 프로필(`Default`, 그 표시 이름도)은 "프로필 없음"이다: 평소의 작업공간 길(사용자 프로필, 또는 `isolate_workspaces`의 임시 문맥)을 쓴다(`bind_profile`이 `DEFAULT_DIR`을 묶지 않는다).
- 평소의 작업공간 창(프로필 없음, 격리 문맥 없음)도 앱이 만든다(`create_default_window_tab`, 앱의 `TabHost::opens_default_profile_windows`가 참): 앱이 전역 요청 문맥
  (`root_cache_path == cache_path`라 CEF의 `GetPrimaryUserProfile`, 디스크의 `Default`)에 창을 만든다(`open_window`의 `DEFAULT_DIR` 길). 예전처럼 CDP의
  `Target.createTarget`(`newWindow`, 문맥 없음)으로 만들면 크롬은 `ProfileManager::GetLastUsedProfile()`에 연다(`chrome/browser/devtools/protocol/target_handler.cc`):
  사용자가 마지막으로 `Profile 1` 창을 썼으면 작업공간이 그 프로필(다른 계정)에 열렸다. 문맥 id를 주는 것으로는 못 고친다(`GetProfileById`는 마지막으로 쓴 프로필과
  CDP가 만든 문맥만 안다). 만든 첫 탭은 앱에 사용자의 기본 프로필인지 확인하고(`tabs_in_users_profile`, 3초까지 다시 묻는다), 끝내 확인하지 못하면 이 실행에서 확인한
  사용자 계정의 문맥(`owner_context`)과 견주며, 아니면 닫고 실패한다. 시작 설정은 건드리지 않는다(기본 프로필의 크롬 세션은 탭리플이 다룬다: `restore.rs`, `exitmark`).
  앱이 없는 환경(헤드리스 시험)과 `isolate_workspaces`(CDP `Target.createBrowserContext`의 문맥 id를 주므로 정해진다)는 예전 길 그대로다.
- 사용자가 다른 프로필을 둔 채 프로필 선택 화면에서 기본 프로필을 지웠으면(크롬은 지우기를 앱을 끝낼 때 마친다) 앱은 기본 프로필에 창을 만들지 않고 거절한다
  (`default_profile_being_deleted`: 지우는 중 목록 `profiles.profile_basenames_deleted`에 `Default`가 있다. 올라 있던 프로필은 다음 시작까지 그 목록에 남는다).
  CEF의 전역 문맥은 지우는 중인 그 프로필을 여전히 가리키고, 크롬은 지우는 중인 프로필에 창을 만들면 앱을 멈춘다(`CreateBrowserWindow`의 CHECK,
  `GetBrowserWindowCreationStatusForProfile`). 에이전트는 `not_found`("the user's default browser profile was removed …, --profile")로 답하고 CDP 길로 물러서지 않는다.
  같은 전역 문맥을 쓰는 앱의 다른 창 만들기(`openurl.rs`, `windows.rs`, `app.rs`)는 이 변경 전부터 같은 길이라 여기서 바꾸지 않았다(남은 일).
- 앱이 만든 작업공간 창(프로필 창, 기본 프로필 창)은 만든 뒤 숨긴 채 에이전트가 CDP `Browser.setWindowBounds`로 사용자의 창 근처(없으면 60,60, 1100×760)에 놓는다
  (`Agent::place_window_of`). CEF는 크롬 스타일 최상위 창을 만들 때 `WindowInfo.bounds`를 버리기 때문이다(`CefBrowserCreateParams::MaybeSetWindowInfo`,
  `browser_host_create.cc`): CDP로 만들던 예전 창과 같은 자리·크기가 된다. 놓지 못하면 로그만 남기고 크롬이 정한 자리에 둔다.
  `user_window`의 뒤 탭(`background_user_tab`)은 여전히 문맥 없는 `Target.createTarget`이다(남은 일, 아래 "남은 것").
- 예전의 이름 규칙(영문 소문자 슬러그)은 없앴다. 경로 탈출만 막는다(`valid_dir_name`: 빈 이름, `.`·`..`, `/`·`\`·NUL).

## 2. 묶기와 창 만들기

1. `tabs.open`·`workspace.create`가 먼저 `profile`을 폴더 이름으로 푼다(`requested_profile`, `agent.rs`의 `tabs_open_noting`·`workspace_create`).
2. `bind_profile`: 작업공간을 처음 열 때 그 폴더 이름에 묶는다(`State::bindings`). 묶인 작업공간은 `workspace_close`까지 그 프로필을 쓴다. 다른 프로필(기본 프로필 포함), 프로필 없이 이미 열린
   작업공간에 프로필 붙이기, `user_window`와 함께 쓰기는 거절한다. 같은 프로필을 여러 작업공간이 함께 쓸 수 있다. 묶기는 그 작업공간의 만들기 잠금(`lock_creation`) 안에서 첫 탭 만들기와
   한 덩어리로 한다(잠금 밖에서는 `check_profile_request`로 미리 살피기만). 응답은 `profile`(표시 이름)과 `profile_dir`(폴더 이름)을 싣는다.
3. `create_profile_window_tab`: 숨김 예약(`reserve_hidden_window`)의 표지 주소로 앱에 창을 부탁한다(`TabHost::open_profile_window`). 앱 쪽(`app/src/profiles.rs::open_window`):
   - **창을 만들 때마다 그 프로필이 아직 사용자의 것인지 본다**: 사용자는 묶인 뒤에도 브라우저에서 그 프로필을 지울 수 있다. 에이전트는 목록(`profile_exists`)에 없으면
     앱에 부탁하지 않고, 앱은 그 폴더가 있고 살아 있는 목록(`profile.info_cache`: 크롬은 지우기 시작할 때 그 항목을 임시 프로필로 바꿔 목록에서 빠진다)에 있으며
     지우는 중 목록(`profiles.profile_basenames_deleted`)에 없는지 본다(이미 문맥을 들고 있어도). 아니면 `PROFILE_GONE`(`profile_gone: `)으로 거절하고 들고 있던 문맥을 놓는다
     (`drop_context`: 앱의 문맥은 그 프로필의 keep-alive를 쥐어 크롬이 지우기를 마치지 못하게 한다). 에이전트는 `not_found`로 거절하고 그 작업공간에 남은 탭이 없으면
     묶임과 그 프로필 문맥을 푼다(`profile_gone`). 앱은 프로필 목록·지우는 중 목록이 바뀔 때도 지운 프로필의 문맥을 놓는다(`release_gone_profiles`, 6절의 감시).
   - **프로필을 만들지 않는다**: 그 폴더가 없으면 문맥을 만들지 않고 거절한다. CEF는 없는 폴더에 새 프로필을 만들기 때문이다(`ProfileManager::CreateProfileAsync`).
   - 문맥: `cache_path` = `<데이터 폴더>/<폴더 이름>`인 `CefRequestContext`(앱이 끝날 때까지 들고 있다, `CONTEXTS`). `accept_language_list`는 주지 않는다(주면 CEF가
     그 값을 프로필의 `intl.accept_languages`·`intl.selected_languages`에 써 넣는다, `browser_prefs::SetInitialProfilePrefs`). `persist_session_cookies`는 0(3절).
   - 문맥에는 사용자의 프로필이 원래 받는 것만 건다: `privacy::apply_profile_prefs`(크롬이 프로필 메뉴로 만든 문맥도 `guard::GuardContextHandler`에서 똑같이 받는다),
     `tabripple://` 요청 검사, 스킴 처리기(`scheme::register_factories_on`: 메모리에만 있는 등록, 작업공간 복원이 여는 자리표시·복사본 화면에 필요하다).
   - 창은 동기로 만든다(`browser_host_create_browser_sync`, 3절). `extra_info`에 `tabripple_omit_from_session_restore: true`를 싣는다(3절의 패치가 읽는다).
4. 첫 탭이 그 프로필에 열렸는지 본다(`check_profile_context`): 앱이 그 탭의 요청 문맥 폴더가 그 프로필 폴더인지 확인해 준다(`TabHost::tabs_in_profile` →
   `targets_in_profile`). 같은 프로필을 쓰는 다른 작업공간이 알려 준 문맥이 있으면 그것과도 같아야 한다. 앱이 가려 주지 못하는 환경(앱 없는 시험)에서는 예전처럼
   사용자 프로필(`owner_context`)·CDP의 기본 문맥·다른 작업공간의 문맥이 아니어야 한다. 앱의 확인을 쓰는 까닭: 사용자가 그 프로필을 자기 창으로 쓰고 있으면 그 프로필이
   크롬의 "마지막으로 쓴 프로필"(CDP의 기본 문맥)이라 기본 문맥 검사로는 맞는 창이 거절된다.
5. 코어에는 문맥을 따로 알리지 않는다(예전의 `Controller::note_agent_context`·`agent_ctxs`는 없앴다). 4절.

### 메모리 프로필로 물러섬 막기

CEF의 `ChromeBrowserContext::InitializeAsync`는 `cache_path == user_data_dir`이면 기본 프로필, `cache_path.DirName() == user_data_dir`이면 그 폴더의 디스크 프로필을 만들거나 올리고,
그 밖에는 로그만 남기고 메모리(시크릿) 프로필로 물러선다. 경로가 데이터 폴더 밖이면 `NormalizeCachePathAndSet`이 `cache_path`를 비운다. 디스크 프로필을 올리지 못한 경우
(`CreateProfileAsync`가 프로필 없이 돌아온다)는 메모리 프로필이 아니라 끝난 문맥이 되어 창 만들기가 실패한다. 그래서 문맥이 준비되면(`context_ready`) 그 문맥의 `cache_path`가
바로 그 프로필 폴더이고 폴더가 있는지 보고(`on_disk`), 아니면 창을 만들지 않고 실패로 답한다(로그인이 남지 않는 창을 그 프로필이라고 내주지 않는다).

### 사용자가 그 프로필을 이미 열어 두었을 때 (CEF 소스로 확인)

- `CefRequestContextImpl::Initialize`는 `cache_path`가 같은 `CefBrowserContext`가 이미 있으면(`CefBrowserContext::FromCachePath`) 새로 만들지 않고 그것을 함께 쓴다
  (설정도 있는 것의 것을 쓴다). 사용자가 프로필 메뉴로 연 프로필은 크롬이 `ChromeBrowserContext::GetOrCreateForProfile`로 `cache_path = profile->GetPath()`인 문맥을 등록해 두므로
  앱의 문맥은 같은 크롬 `Profile` 하나를 쓴다: 두 번째 프로필 인스턴스나 폴더 잠금 다툼이 없다. 스킴 처리기 등록도 그 브라우저 문맥에 걸린다.
- 경로 글자가 다르면(심볼릭 링크 등) 새 `ChromeBrowserContext`가 `CreateProfileAsync`로 이미 올라 있는 같은 `Profile`을 받는다(여전히 하나의 프로필). 그때는 `on_disk`의 글자 비교가
  실패해 창을 만들지 않는다(안전한 쪽).

## 3. 크롬 스스로의 세션 복원과 사용자의 시작 설정

크롬은 프로필에 창이 하나도 없다가 생길 때(`Browser` 생성자 → `SessionService::WindowOpened` → `RestoreIfNecessary`, 맥은 `has_open_trackable_browsers_`가 거짓이고
독·메뉴 막대에서 연 새 창이 아닐 때) 그 프로필의 `session.restore_on_startup`이 "이어서 열기"(1)면 지난 세션을 되살린다. `browser`를 주면 첫 창의 탭을 그 창에 넣는다.
에이전트의 숨김 창이 그 프로필의 첫 창이면 사용자의 지난 창들이 갑자기 뜨거나 숨김 창에 들어간다.

고른 길(`create_browsers`, `put_back_restore`):

- 그 프로필에 열린 창이 있으면(사용자 창이든 에이전트 창이든) 복원이 일어나지 않으므로 아무것도 하지 않는다.
- 열린 창이 없으면 숨김 창을 만드는 동안만 시작 설정을 "새 탭 페이지"(5)로 두고, 창을 **동기로** 만든 뒤(`WindowOpened`는 `Browser` 생성자 안에서 불리므로 돌아왔을 때는 이미 지났다)
  곧바로 사용자의 값으로 되돌린다. 사용자의 값이 "이어서 열기"가 아니면 처음부터 쓰지 않는다.
- CEF는 그 프로필의 `ChromeBrowserContext`를 처음 만들 때 시작 설정을 써 넣는다(`ProfileCreated`: `persist_session_cookies`가 1이면 1, 아니면 5. 크롬이 프로필 메뉴로 만드는
  문맥은 기본 설정이라 5). 앱은 0으로 만들어 첫 창 동안 복원이 일어나지 않게 하고, 그 프로필에 열린 창이 없을 때 문맥을 만들면 만들기 **전에** 되돌릴 사용자의 값을 정해 두었다가
  첫 창을 만든 뒤(만들 창이 없게 됐어도) 그 값으로 되돌린다:
  - 되돌릴 값은 이 실행에서 그 프로필의 탭이 닫힐 때마다 읽어 둔 **살아 있는 값**이다(`browser_closed` → `LIVE_RESTORE`, 사용자가 정한 값이면 그 값, 아니면 "정한 적 없음").
    크롬은 `Preferences`를 몇 초 늦게 쓰므로(`ImportantFileWriter`) 사용자가 설정을 바꾸고 곧 그 프로필의 창을 모두 닫으면 파일에는 아직 옛 값이 있다. 그 프로필의 창이 없으면
    CEF의 문맥이 내려가 다음 문맥이 새로 만들어지고 CEF가 그 값을 덮어쓰므로, 덮어쓰기 전에 읽을 길은 이것뿐이다. 이 실행에서 그 프로필의 탭이 없었으면(설정을 바꿀 화면도 없었다)
    `Preferences` 파일(`/session/restore_on_startup`)의 값이고, 거기도 없으면 크롬 기본으로 되돌린다.
  - 되돌릴 때 지금 값이 앱·CEF가 둔 "새 탭 페이지"(5)가 아니면 쓰지 않는다(`may_put_back`): 그 사이 사용자나 동기화가 더 새 값을 썼다. 앱이 든 값으로 더 새 값을 덮지 않는다.
- 사용자의 세션 파일(`Sessions/Session_*`)은 지우지 않는다(예전의 `before_browser_start`는 없앴다). 끝낼 때 "이어서 열기"로 바꾸던 일(`quit_starting`·`quit_cancelled`)도 없앴다:
  만료 없는 로그인 쿠키가 다음 실행에 남는지(`ProfileImpl::ShouldRestoreOldSessionCookies`)는 크롬처럼 사용자의 그 프로필 시작 설정이 정한다.
- 탭리플 자신의 세션 복원(`session.json`, `exitmark::drop_chromium_session`)은 기본 프로필(`Default`)만 다룬다. 기본 프로필이 아닌 프로필의 창은 지금도 크롬에 맡기므로
  (코어가 그 탭을 세션에 넣지 않는다) 여기서도 그 길을 바꾸지 않는다.
### 에이전트 창과 그 프로필의 크롬 세션 (크로미움 패치 0002, 아직 빌드하지 않음)

크로미움에는 세션 복원에 들지 않는 창을 만드는 스위치가 있다: `BrowserWindowCreateParams::omit_from_session_restore`(`BrowserInitState`). 켜진 창은
`SessionServiceBase::ShouldTrackBrowser`가 거짓이라 `SessionService::WindowOpened`(첫 창의 `RestoreIfNecessary`), 창 세기(`has_open_trackable_browsers_`), 탭 기록에서 모두 빠진다
(`ExitTypeService`, 끝내기의 세션 처리도 본다). CEF는 이것을 열어 주지 않으므로 패치 `scripts/patches/chromium/0002-omit-agent-windows-from-session-restore.patch`가
`ChromeBrowserHostImpl::CreateBrowser`에서 `extra_info["tabripple_omit_from_session_restore"]`가 참인 창에 켜고, 그런 창이 연 팝업에도 켠다.
팝업은 크롬이 만든다: 앱의 클라이언트에는 `LifeSpanHandler`가 없어 CEF가 팝업 만들기를 크롬에 맡기고(`CefBrowserInfoManager::CanCreateWindow`의
`use_default_browser_creation`), 크롬의 내비게이터가 `NEW_POPUP`으로 새 창을 만든다. 패치는 그 자리(`browser_navigator.cc`의 `GetBrowserAndTabForDisposition`)에서
연 쪽 창(`NavigateParams::browser`)이 빠진 창이면 팝업도 뺀다(로그인 팝업이 그 프로필의 세션에 들거나 지난 세션을 되살리지 않는다).
CEF의 `ChromeBrowserDelegate::AddWebContents` 길은 클라이언트가 팝업을 직접 만들 때만 타므로 고치지 않는다.
앱은 작업공간 창(프로필 창, 기본 프로필 창)을 만들 때 늘 이 열쇠를 싣는다(`profiles::OMIT_FROM_SESSION_RESTORE`): 패치 없는 CEF는 무시한다(렌더러에 넘길 뿐, 앱은 렌더러 처리기가 없다).
패치는 `git apply --check`로 지금 소스(`~/cef-build/chromium/src`)에 맞는 것만 확인했다. 컴파일·빌드(`build-cef.sh`, 몇 시간)는 하지 않았다.
격리 문맥 작업공간의 창(CDP `Target.createTarget`)은 이 열쇠를 싣지 않는다(시크릿 문맥이라 세션이 없다).
탭을 끌어내 만든 창은 크롬이 원래 창의 값을 이어받는데(`TabDragController::CreateBrowserForDrag` → `BrowserWindowCreateParams::Clone`), 앱은 그 창을 사용자 창으로 다루므로
(`hidden_ws`: 끌어 온 탭은 그 창에서 태어난 탭이 아니다) 패치가 그 자리에서 다시 끈다: 사용자가 넘겨받은 작업공간 창에서 끌어낸 창은 그 프로필의 세션에 든다.
"탭을 새 창으로 이동"(`MoveTabsToNewWindow`), Cmd+N(`NewEmptyWindow`)은 원래부터 새 값으로 만들어 이어받지 않는다.
링크를 새 창으로 여는 것(`NEW_WINDOW`)도 이어받지 않는다: 에이전트 탭의 그런 열기는 앱이 가로채고(`route_link_open`), 그 밖의 새 창은 연 탭이 없어 앱이 사용자 창으로 다룬다.
연 쪽 탭이 없는(`noopener`) 팝업은 앱이 사용자 창으로 보이지만 패치는 세션에서 뺀다(드문 경우로 남겼다).

패치를 넣기 전까지 남는 것(앱만으로는 막을 수 없다):

- (a) 사용자가 그 프로필의 마지막 보통 창을 닫을 때 숨김 작업공간 창이 열려 있으면, 크롬은 그 창을 "마지막 창"(나중에 되살릴 보류 닫기)으로 두지 않고 닫힌 창으로 적는다:
  그 프로필의 "이어서 열기"가 사용자의 그 창을 되살리지 못한다. 크롬이 닫기를 적는 때(`SessionService::WindowClosing`)에 숨김 창을 세지 않게 할 앱 쪽 길이 없고,
  숨김 창을 먼저 닫는 것은 에이전트의 작업을 사용자의 창 닫기로 끊는 일이라 하지 않았다.
- (b) 에이전트 창의 탭도 그 프로필의 세션 파일에 든다. 앱을 정상으로 끝낼 때는 앱이 에이전트 탭을 먼저 닫고(`close_agent_tabs`) 나머지도 탭 하나씩 닫으므로
  (CEF의 `DoCloseBrowser` → `CloseWebContentsAt`, 탭마다 `TabClosed`가 바로 적힌다) 에이전트 탭은 닫힌 것으로 적힌다(소스를 읽어 판단, 실제로 확인하지 않음).
  비정상 종료(충돌, 감시 스레드의 `_exit`, 강제 종료)면 마지막으로 저장된 세션에 에이전트 탭이 남아 사용자가 그 프로필을 열 때 보통 탭으로 되살아날 수 있다.
- 에이전트 창이 그 프로필의 첫 창이었으면 크롬은 그때 지난 세션을 "지난 세션"으로 옮긴다(`MoveCurrentSessionToLastSession`, 복원하지 않는 첫 창과 같다).
  위의 시작 설정 다루기는 이때 지난 세션이 되살아나지 않게 할 뿐이다.

## 4. 사용자의 탭과 에이전트의 탭 (코어 `core/src/doc.rs::set_ctx_kind`)

같은 크롬 프로필은 CDP 브라우저 문맥 id도 하나다: 사용자가 그 프로필로 연 창과 에이전트의 숨김 창이 같은 문맥에 든다. 그래서 문맥으로 에이전트 탭을 가르지 않는다.

- 기본 프로필이 아닌 디스크 프로필의 탭은 지금처럼 `CtxKind::Incognito`(사적 탭)다: 동결하지 않고 사용자 세션에 넣지 않는다. 사용자가 프로필 메뉴로 연 창의 탭이 받는 대접이
  에이전트가 그 프로필을 쓰기 전과 같다. 예전 코드는 에이전트가 그 문맥을 알리면 그 문맥의 모든 탭을 `AgentIsolated`로 바꿔 사용자의 탭까지 바뀌었다.
- 에이전트의 탭은 탭마다 다룬다: 작업공간 탭(`agent_tabs`, 코어의 `no_session`)이고, 메뉴는 작업공간 창을 고르지 않는다(`menufeeds::front_user_window`).
- 글꼴 모으기(`fonttee::user_profile`)는 디스크 프로필이면 건다(예전의 `ai-profile-` 제외는 없앴다: 사용자의 다른 프로필은 원래 걸렸다).

## 5. 사용자가 직접 조작하는 창

- Cmd+N·새 시크릿 창: 크롬 그대로다(그 창 프로필의 새 창). 예전에는 작업공간 프로필 창의 Cmd+N을 사용자 기본 프로필로 돌렸는데(`windows::run_command_in_users_profile`, 없앴다),
  그 프로필이 이제 사용자의 것이라 그 프로필의 새 창은 사용자가 다룰 수 있는 사용자 창이다.
- Cmd+T: 넘겨받은 작업공간 창이 기본 프로필이 아닌 프로필에 있으면 같은 창에 새 탭을 만들고 그 작업공간의 탭으로 올린다(`profiles::route_command` → `Agent::user_opened_tab_beside`).
  작업공간 탭이 아닌 창(사용자가 프로필 메뉴로 연 자기 창)은 크롬에 맡긴다.
- `open --user-window`는 사용자 기본 프로필(`CtxKind::Regular`)의 탭만 열어 준 탭으로 쓴다.

## 6. "마지막으로 쓴 프로필" 지키기 (`app/src/profiles.rs::guard_local_state`)

크롬은 창이 앞에 오면 그 프로필을 `profile.last_used`(Local State)에, 창이 열린 프로필을 `profile.last_active_profiles`에 적는다(`ProfileManager::OnBrowserActivated`·`SaveActiveProfiles`).
`last_used`는 CDP의 기본 문맥이기도 하다. 숨김 작업공간 창만 있는 프로필이 이 값이 되면 안 되지만, 사용자가 자기 창으로 쓰는 프로필은 크롬처럼 그대로 둔다.

- 켜질 때의 두 값은 받아들인 값으로 적는다(지난 실행의 사용자의 값이다, 고치지 않는다).
- 값이 바뀌면(설정 감시, 알림 안에서 쓰지 않고 UI 스레드의 다음 차례로 넘긴다: 맥 빌드의 `base::ObserverList`는 재진입을 막는다) `last_used_fix`·`last_active_fix`:
  이미 받아들인 값, 사용자가 자기 창(작업공간 창이 아닌 창, `hidden_ws::is_not_workspace`, 에이전트 탭이 아닌 탭)을 연 프로필은 받아들인다.
  그 밖(숨김 작업공간 창만 있는 프로필)은 `last_used`를 앞서 받아들인 값(없으면 `Default`)으로 되돌리고, `last_active_profiles`에서는 그 항목을 뺀다.
- `last_used`는 기본 프로필도 같다: 사용자가 `Profile 1` 창을 쓰는 동안 기본 프로필의 숨김 작업공간 창을 만들면 CEF가 그 창을 보이며(`Show`) 크롬이 활성 창으로 적어
  `Default`가 된다. 사용자 창에 기본 프로필(전역 문맥)의 탭이나 시크릿 탭(폴더가 없어 어느 프로필인지 모른다, 크롬은 시크릿 창도 원래 프로필로 적는다)이 있을 때만 받아들이고
  (`user_may_use_default`), 아니면 앞서 받아들인 값으로 되돌린다. `last_active_profiles`의 `Default`는 그대로 둔다(기본 프로필의 세션은 탭리플이 다룬다).
- 되돌릴 프로필을 지금 쓸 수 없으면(목록에 없거나 지우는 중, `listed_and_kept`) 되돌리지 않고 크롬의 값을 받아들인다: 사용자가 마지막으로 쓴 프로필을 지우면 크롬은
  다른 프로필을 `last_used`로 적는다(`DeleteProfileHelper::FinishDeletingProfile`). 지운 프로필로 되돌리면 크롬이 다음 시작에 없는 프로필을 열려 한다.
- 기본 프로필이 아닌 프로필의 탭이 닫힐 때마다도 다시 본다(`browser_closed` → `post_scrub`): 사용자가 그 프로필의 마지막 자기 창을 닫아 숨김 작업공간 창만 남으면
  크롬은 그 프로필에 창이 남았으니 `last_active_profiles`를 고치지 않는다(`ProfileManager::OnBrowserClosed`는 그 프로필의 창 수가 0이 될 때만 쓴다). 그래서 앞서 받아들인
  항목이라도 지금 그 프로필의 창이 모두 작업공간 창이면 뺀다(`only_workspace_windows_in`). 사용자 창이 있는 프로필과 지금 창이 없는 프로필(켜질 때 받아들인 지난 실행의 값)은 그대로다.
- 뺀 프로필은 적어 둔다(`REMOVED_ACTIVE`). 사용자가 그 프로필에 다시 자기 창을 열면(숨김 작업공간 창이 남아 있어 크롬의 그 프로필 창 수는 0이 된 적이 없으므로
  크롬은 목록에 다시 넣지 않는다: `ProfileManager::OnBrowserOpened`는 첫 창일 때만 넣는다) 목록 끝에 다시 넣는다. 다시 보는 때는 `hidden_ws`가 창을 사용자 창으로
  정할 때다(`profiles::user_window_shown`, 뺀 프로필이 있을 때만).
  끝낼 때는 따로 하지 않는다: 끝내기는 탭을 하나씩 닫으므로 닫힐 때마다 이 길이 돈다.
- 같은 감시가 프로필 목록(`profile.info_cache`)과 지우는 중 목록(`profiles.profile_basenames_deleted`)도 본다: 사용자가 지운 프로필의 문맥을 놓는다(2절 3).

## 7. 저장과 복원 (`wspersist`)

- 작업공간 저장 파일(`workspaces.json`, 금고 암호화)의 `profile`은 폴더 이름이다(사용자가 프로필 이름을 바꿔도 이어진다).
- 열린 작업공간의 프로필을 사용자가 지운 뒤 그 작업공간의 창을 다시 만들면 거절하고 묶임을 푼다(2절 3, `profile_gone`, `not_found`).
- 되살릴 때(`restore_workspace`) 그 폴더가 지금 사용자의 목록에 있어야 연다(`profile_exists`). 사용자가 그 프로필을 지웠으면 만들지 않고 그 작업공간을 되살리지 않는다:
  다른 복원 실패처럼 로그를 남기고(`agent: a saved workspace's browser profile no longer exists; …`, 그다음 `could not be restored (not_found)`) 파일에 남긴다. 목록을 읽지 못하면 `unavailable`로 같다.
- 예전 판이 저장한 `ai-profile-` 이름(예: `work`)은 폴더 이름이 아니므로 목록에 없어 되살아나지 않고 파일에 남는다(옮기는 코드는 두지 않았다).

## 8. 다른 기능과의 관계

| 기능 | 프로필 작업공간에서 |
|---|---|
| 탭 동결·복사본 | 하지 않는다(기본 프로필이 아닌 프로필의 탭은 사용자 탭도 원래 하지 않는다) |
| 사용자 세션 | 에이전트 탭은 들지 않는다. 작업공간 저장 파일에 폴더 이름과 함께 들고, 다음 실행에 같은 프로필로 되살아난다 |
| `login_sites` / `isolate_workspaces` | 기본 프로필의 쿠키를 복사하지 않는다(`sync_logins`가 프로필 문맥을 건너뛴다). `isolate_workspaces`를 켜도 프로필 작업공간은 그대로 쓸 수 있다 |
| `web_read` | `workspace`를 주지 않으면 늘 기본 프로필의 계정이다. 프로필 작업공간을 주면 그 프로필의 쿠키(그 작업공간의 열린 탭에 `Network.getCookies`)와 `fallback` 탭. 계정은 호출마다 한 번 정하고 요청할 때 다시 지킨다(`light.rs`) |
| 조종권·`handoff` | 평소 작업공간 창과 같다. 사용자가 넘겨받은 창에서 로그인하면 크롬의 비밀번호 저장 말풍선이 그 프로필에 저장한다 |
| 데이터 유출 잠금 | 프로필 작업공간의 페이지를 읽으면 로그인한 내용을 읽은 것으로 보고 잠금을 건다 |
| 방문 기록 | 에이전트가 연 페이지는 그 프로필의 방문 기록에 남는다(크롬 프로필을 함께 쓰므로) |
| 데이터 지우기(`wipe_all`) | 크롬 프로필은 지우지 않는다 |
| 프로필 관리 | 사용자가 브라우저에서 한다. 에이전트에는 목록(`profiles`)만 있다 |

## 9. 시험

- 단위: `agent/src/profiles.rs`(`Local State` 읽기, 표시 이름·폴더 이름 고르기, 없는 이름·겹치는 이름, 기본 프로필, 폴더 이름 검사),
  `agent/src/profile_tests.rs`(가짜 브라우저: 고르기가 아무것도 만들지 않음, 기본 프로필은 묶지 않음, 묶기 규칙과 만들기 잠금, 앱 없을 때, 앱의 살아 있는 목록,
  프로필이 없어진 저장 작업공간, web_read 계정과 조종권, Cmd+T 탭 올리기, 명령줄, 프로필 없는 작업공간 창을 앱이 기본 프로필에 만들고 그 자리에 놓으며, 기본 프로필을 지웠으면 거절하고, 확인하지 못하면 닫기
  `a_workspace_without_a_profile_opens_in_the_users_default_profile_through_the_app`, 묶인 프로필을 지우면 거절하고 묶임 풀기
  `a_workspace_whose_profile_the_user_removed_is_refused_and_unbound`), `core/src/doc.rs`(`tabs_of_another_user_profile_are_classified_by_context_alone`),
  `app/src/profiles.rs`(기본 프로필 판단, 문맥 폴더 → 프로필 폴더, `Preferences`의 시작 설정 읽기, `last_used`·`last_active_profiles` 규칙(마지막 자기 창을 닫은 프로필 빼기와
  다시 넣기, 기본 프로필의 숨김 창, 지운 프로필로 되돌리지 않기 포함),
  더 새 시작 설정을 덮지 않기), `app/src/hidden_ws.rs`(사용자의 입력·프로필 선택 화면만 사용자 창을 부른다, 에이전트가 다룬 창만 막는다).
- 헤드리스(`cargo test --test profiles`, Chrome for Testing, 창 없음):
  - `user_profile_workspaces_keep_their_own_logins`: 앱 대신 프로필마다 CDP 문맥 하나를 쓰는 가짜 창 주인으로 에이전트 흐름 전체(목록, 없는 이름 거절, 기본 프로필은 평소 길,
    분리·공유, web_read, 동결 제외, 폴더 이름으로 저장, 닫아도 남기).
  - `a_saved_profile_workspace_comes_back_in_its_profile`: 저장 파일의 프로필 작업공간이 같은 프로필로 되살아나고, 없어진 프로필의 작업공간은 되살아나지 않고 파일에 남는다.
  - `a_profile_the_user_used_last_is_accepted_when_the_app_confirms_the_window`: 프로필 문맥이 CDP의 기본 문맥이어도 앱이 확인하면 받고, 앱이 아니라고 하면 받지 않는다.
  - `a_chrome_profile_keeps_its_logins_across_a_restart_and_is_listed`: 진짜 크로미움을 껐다 켜며 `Profile 1`의 쿠키가 남고 `Default`와 섞이지 않으며, 크로미움이 쓴 `Local State`에서 그 프로필을 읽는다.

### 진짜 앱에서만 확인할 수 있는 것 (아직 확인하지 않음)

1. 사용자가 그 프로필을 열어 둔 채(또는 닫아 둔 채) 에이전트가 같은 프로필로 작업공간을 열 때 창이 그 프로필에 열리고 숨김 정책이 첫 표시 전에 가져가는지, 로그인이 공유되는지.
2. 그 프로필에 열린 창이 없을 때 시작 설정이 "이어서 열기"인 프로필에서 지난 창이 되살아나지 않고, 그 뒤 시작 설정이 사용자의 값으로 돌아와 있는지(크롬 설정 화면에서 확인).
3. 사용자의 그 프로필에 숨김 작업공간 창만 있을 때 사용자가 프로필 메뉴에서 그 프로필을 고르면, 크롬은 새 창을 열지 않고 그 프로필의 기존 창을 앞으로 가져온다
   (`profiles::SwitchToProfile(always_create=false)` → `OpenBrowserWindowForProfile` → `FindTabbedBrowser` → `Activate` → `makeKeyAndOrderFront:`, 클릭을 처리하는 중에 바로).
   크롬에는 숨김 창을 이 찾기에서 뺄 자리가 없다(맥에서 `IsOnCurrentWorkspace`는 늘 참). 그래서 `hidden_ws`의 `make_key_and_order_front`가 이미 숨긴 창에 온 이 요청을
   사용자의 요청으로 보면(`user_asks_for_window`) 그 창은 숨긴 채 두고 `profiles::post_users_window_for`로 그 프로필의 사용자 창을 준다: 그 프로필에 사용자 창이 있으면 그 창을 앞으로,
   없으면 숨은 창의 탭에서 크롬의 "새 창" 명령으로 그 프로필의 새 창을 연다(새 탭 페이지 창이라 사용자 창으로 정해진다). 사용자의 요청으로 보는 경우:
   - 사용자가 지금 처리 중인 자기 입력(마우스·키, `isHandlingSendEvent`, 1초 안, 숨은 창의 이벤트가 아님)에서 나왔다(프로필 메뉴).
   - 이벤트 처리 밖이지만 지금 키 창이 크롬이 따로 띄운 창(크로미움 views 창이되 브라우저 창·말풍선·숨은 창이 아님, `standalone_chrome_window_is_key`)이다: 프로필 선택 화면
     (`ProfilePicker`, 웹 화면이라 렌더러의 메시지를 받아 `PickProfile` → `SwitchToProfile`로 같은 길을 비동기로 탄다. 그때 선택 화면은 아직 열려 있고 키 창이다).
     같은 숨은 창에 1초 안에 다시 온 요청은 하나로 본다(`picker_repeat`).
   - 어느 쪽이든 에이전트가 방금 **바로 그 창**을 다뤘으면 아니다(`agent_touched`: 그 창에 든 탭을 고르는 중 `quiet_targets`, 그 창의 크롬 명령 `expect_activity_in`,
     사용자의 입력 밖에서 크롬이 그 숨은 창을 앞에 두거나 키 창으로 만들려 한 지 0.4초 안). 예전에는 앱 전체의 막기(`SUPPRESS_UNTIL`, 어느 작업공간 창이든)를 봐서
     에이전트가 다른 작업공간에서 일하는 동안 사용자의 프로필 고르기가 삼켜졌다. 앱 활성화 막기는 지금도 앱 전체다(`suppressed`, 고른 경우는 `user_command`로 지나간다).
   - 숨은 팝업 창(탭 하나에 그 탭을 연 탭이 있는 창, `handler::window_is_lone_popup`)을 올리라는 요청은 선택 화면이 키 창이어도 고르기로 보지 않는다: 크롬의 고르기는
     그 프로필의 탭 창만 찾는다(`FindTabbedBrowser`). 선택 화면이 키 창인 채로 숨은 창의 페이지가 자기 숨은 팝업에 `focus()`를 불러도 사용자 창을 열지 않는다.
   - 선택 화면에서 고르면 크롬은 창을 올린 바로 뒤에 고른 페이지를 그 창(숨은 창)에 연다: "수정"은 프로필 관리 화면(`OnSwitchToProfileComplete` → `MaybeOpenPageInBrowser`
     → `ShowSettingsSubPage`), 선택 화면을 주소와 함께 열었으면 그 주소. 그래서 고를 때 가장 새 탭 번호를 적어 두고(`handler::newest_browser_id`), 그 뒤 숨은 창에 생긴
     에이전트의 것이 아닌 탭이 있으면(`profiles::chosen_page`, 앱이 그 탭을 알 때까지 0.1초씩 다섯 번 기다린다) 그 프로필의 새 사용자 창을 열어 그 주소를 열고
     숨은 창의 그 탭은 닫는다(`open_chosen_page`). 없으면 예전처럼 사용자 창을 앞으로 가져오거나 새 탭 페이지 창을 연다.
   독 아이콘 다시 열기는 이 길을 타지 않는다(크롬은 늘 새 창을 만들고, 앱의 `windows::reopen`도 그렇다).
   진짜 앱에서 확인할 것: 프로필 메뉴와 프로필 선택 화면에서 고르면 그 프로필의 새 창이 앞에 뜨고 숨은 창은 숨은 채 에이전트의 것으로 남는지, 에이전트가 다른 작업공간에서
   탭을 고르는 중에도 그런지. 선택 화면의 "수정"이 사용자 창에 프로필 관리 화면을 열고 숨은 창에는 그 탭이 남지 않는지.
   선택 화면이 키 창인 채로 숨은 **탭 창**의 페이지가 `window.focus()`를 부르면 사용자 창이 하나 열릴 수 있다(드문 경우로 남겼다).
4. 숨김 창만 있는 프로필이 `profile.last_used`가 되지 않고, 사용자가 그 프로필의 자기 창을 앞에 두면 그 값이 그대로 남는지.
   사용자가 `Profile 1` 창만 쓰는 동안 프로필 없는 작업공간을 열어도 `last_used`가 `Profile 1`로 남는지.
5. 넘겨받은 프로필 작업공간 창의 Cmd+N이 그 프로필의 새 사용자 창을, Cmd+T가 그 작업공간의 탭을 여는지. 비밀번호 저장 말풍선이 그 프로필에 저장되는지.
6. 사용자가 `Profile 1` 창을 마지막으로 썼을 때 프로필 없는 작업공간(과 `--profile Default`)의 창이 `Default`에 숨은 채 열리는지(앱이 전역 문맥으로 만든 창도 첫 표시 전에
   숨김 정책이 가져가는지, `Browser.setWindowBounds`로 CDP 길과 같은 자리·크기에 놓이는지, 놓는 동안 보이지 않는지).
7. 작업공간이 쓰던 프로필을 사용자가 프로필 메뉴에서 지우면 크롬이 지우기를 마치는지(앱이 문맥을 놓는지), 그 작업공간을 다시 열면 거절되는지.
   다른 프로필이 있을 때 기본 프로필을 지운 뒤 프로필 없는 작업공간을 열면 앱이 멈추지 않고 거절되는지.
8. 사용자가 그 프로필의 설정에서 시작 설정을 바꾸고 곧바로 그 프로필의 창을 모두 닫은 뒤 에이전트가 그 프로필의 작업공간을 열면 사용자가 방금 바꾼 값이 남는지.
9. 숨김 작업공간 창만 남은 프로필이 `last_active_profiles`에서 빠지는지(Local State), 그 뒤 사용자가 그 프로필의 창을 다시 열면 목록에 다시 드는지.
10. 패치 0002를 넣어 빌드한 뒤: 에이전트 창만 있는 프로필에서 첫 창이 지난 세션을 되살리지 않는지, 사용자의 마지막 창이 "이어서 열기"로 되살아나는지, 에이전트 탭이 되살아나지 않는지.
    숨은 작업공간 창의 로그인 팝업이 그 프로필의 첫 세션 창이 되어 지난 세션을 되살리지 않는지, 넘겨받은 창에서 끌어낸 창이 다음 실행에 되살아나는지.
