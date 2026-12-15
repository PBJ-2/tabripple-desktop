// 주소가 정해진 공유 워커(blob 주소는 만들 때마다 다른 워커다): 연결한 탭에 "shared"를 보낸다. 탭이 모두 닫히면 끝나고, 다시 열면 같은 주소로 새로 시작된다.
onconnect = (e) => e.ports[0].postMessage('shared');
