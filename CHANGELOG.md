# Changelog

## [1.97.0](https://github.com/chrisjenx/pooltime/compare/v1.96.0...v1.97.0) (2027-01-02)


### Features

* **app:** an assistant's page shows what a session asks, and you answer it there ([#941](https://github.com/chrisjenx/pooltime/issues/941)) ([90bb3a4](https://github.com/chrisjenx/pooltime/commit/90bb3a48e367d5f1bca69acca1acf321146953bf))
* **fleet:** an assistant from the pool alone, on one Mac ([#974](https://github.com/chrisjenx/pooltime/issues/974)) ([3e4740d](https://github.com/chrisjenx/pooltime/commit/3e4740dff0afd313cac26d1ccf44474563642b0e))
* **fleet:** an assistant's list says what its sessions run on, and when a smaller model pays ([#915](https://github.com/chrisjenx/pooltime/issues/915)) ([f1888a8](https://github.com/chrisjenx/pooltime/commit/f1888a8c6f21a0dfcf1ace2b40427839a4bccd8b))
* the import from bro-cli (`pooltime import bro`, `pooltime setup --import-bro`) is gone ([c88ae95](https://github.com/chrisjenx/pooltime/commit/c88ae95f07fa0a5146a868990738305ba3119e34))
* **view:** paste or drop a picture into the line on an assistant's page ([#934](https://github.com/chrisjenx/pooltime/issues/934)) ([d3633b0](https://github.com/chrisjenx/pooltime/commit/d3633b00c719848b5e1352570d997325d3dbb6fa))


### Bug Fixes

* **app:** a message no longer waits for a question that is over ([#918](https://github.com/chrisjenx/pooltime/issues/918)) ([25f8781](https://github.com/chrisjenx/pooltime/commit/25f87811b2a85001c538be9adcb22e7e90c91fe6))
* **app:** a new question with the same words as the answered one shows ([#980](https://github.com/chrisjenx/pooltime/issues/980)) ([b068b1c](https://github.com/chrisjenx/pooltime/commit/b068b1ca59912a7f3b1fa59ffa070de56b4760d9))
* **app:** a question right after a reply shows ([#966](https://github.com/chrisjenx/pooltime/issues/966)) ([759ac40](https://github.com/chrisjenx/pooltime/commit/759ac40b0583a836809530559b4ee81a43b48464)), refs [#926](https://github.com/chrisjenx/pooltime/issues/926)
* **fleet:** a "needs you" whose script has ended is no longer asked of you ([#996](https://github.com/chrisjenx/pooltime/issues/996)) ([14b971a](https://github.com/chrisjenx/pooltime/commit/14b971a49d5ac190e24d7f9b8245faa22ea5a2ae)), refs [#993](https://github.com/chrisjenx/pooltime/issues/993)
* **fleet:** a connection to the fleet server that went silent is replaced within half a minute ([58ac152](https://github.com/chrisjenx/pooltime/commit/58ac1521184a3f3c762f22ef7c0c3c81225994fd))
* **fleet:** a conversation open in the app goes on after its session moves ([#922](https://github.com/chrisjenx/pooltime/issues/922)) ([372e040](https://github.com/chrisjenx/pooltime/commit/372e0409fdb00c0527ca3791d5889782b27b43ab)), refs [#917](https://github.com/chrisjenx/pooltime/issues/917)
* **fleet:** a conversation opened during a move loads once the session is there ([#944](https://github.com/chrisjenx/pooltime/issues/944)) ([d7e581b](https://github.com/chrisjenx/pooltime/commit/d7e581bc89efa5a22226355a78c81787237daaef)), refs [#924](https://github.com/chrisjenx/pooltime/issues/924)
* **fleet:** a machine that left the fleet no longer holds back the others' updates ([58ac152](https://github.com/chrisjenx/pooltime/commit/58ac1521184a3f3c762f22ef7c0c3c81225994fd))
* **fleet:** a machine's sessions stay reachable when its Claude Code can't be asked for its version ([58ac152](https://github.com/chrisjenx/pooltime/commit/58ac1521184a3f3c762f22ef7c0c3c81225994fd))
* **fleet:** a message kept for an away machine no longer answers a question asked meanwhile ([#930](https://github.com/chrisjenx/pooltime/issues/930)) ([d67133a](https://github.com/chrisjenx/pooltime/commit/d67133a9579222672c1ff5d84714098406b2b4ae)), refs [#923](https://github.com/chrisjenx/pooltime/issues/923)
* **fleet:** a project's memory index keeps its lines when the memory folder was gone on one machine ([#970](https://github.com/chrisjenx/pooltime/issues/970)) ([3ac1a6c](https://github.com/chrisjenx/pooltime/commit/3ac1a6c8032014bff68c3176fd81aaca3190224c))
* **fleet:** a question's phone notification that a limit holds back goes later ([#960](https://github.com/chrisjenx/pooltime/issues/960)) ([0f9f94f](https://github.com/chrisjenx/pooltime/commit/0f9f94ffd01efb40186aedf2e8b9ef18e1e8af01)), refs [#927](https://github.com/chrisjenx/pooltime/issues/927)
* **fleet:** a reply that wakes a session arrives also when its process crashed before it had read it ([#975](https://github.com/chrisjenx/pooltime/issues/975)) ([0d06f82](https://github.com/chrisjenx/pooltime/commit/0d06f82d2121d51e71d8c32e73dc635d08c3f4e6))
* **fleet:** a session's tools come back after a refusal, and signed-in callers meet no rate limit ([#961](https://github.com/chrisjenx/pooltime/issues/961)) ([409c683](https://github.com/chrisjenx/pooltime/commit/409c683dae7a497016fd19cb891a05631be5791c))
* **fleet:** a slow answer no longer counts as a broken direct path ([58ac152](https://github.com/chrisjenx/pooltime/commit/58ac1521184a3f3c762f22ef7c0c3c81225994fd))
* **fleet:** an answered permission prompt no longer stays open after a power cut ([58ac152](https://github.com/chrisjenx/pooltime/commit/58ac1521184a3f3c762f22ef7c0c3c81225994fd))
* **fleet:** an MCP sign-in is kept when the browser closes before it is done ([58ac152](https://github.com/chrisjenx/pooltime/commit/58ac1521184a3f3c762f22ef7c0c3c81225994fd))
* **fleet:** changing a session's model keeps Allow and Deny on its open prompt ([#964](https://github.com/chrisjenx/pooltime/issues/964)) ([572feb5](https://github.com/chrisjenx/pooltime/commit/572feb59c9dd5215ef3e05f67dabbd7186427d5f)), refs [#928](https://github.com/chrisjenx/pooltime/issues/928)
* **fleet:** finished worktrees no longer stay for a space in an ignored file's name or a second pull request ([58ac152](https://github.com/chrisjenx/pooltime/commit/58ac1521184a3f3c762f22ef7c0c3c81225994fd))
* **fleet:** fleet_start says when a session may have started all the same ([58ac152](https://github.com/chrisjenx/pooltime/commit/58ac1521184a3f3c762f22ef7c0c3c81225994fd))
* **fleet:** history before a very large message can be reached, and the file search finds names with accents ([58ac152](https://github.com/chrisjenx/pooltime/commit/58ac1521184a3f3c762f22ef7c0c3c81225994fd))
* **fleet:** pooltime ssh no longer cuts off the end of a command's output for a slow reader ([58ac152](https://github.com/chrisjenx/pooltime/commit/58ac1521184a3f3c762f22ef7c0c3c81225994fd))
* **fleet:** rewind works on the current conversation after a /clear ([58ac152](https://github.com/chrisjenx/pooltime/commit/58ac1521184a3f3c762f22ef7c0c3c81225994fd))
* **fleet:** the pictures of a question stay until it is answered ([#908](https://github.com/chrisjenx/pooltime/issues/908)) ([b59b4e8](https://github.com/chrisjenx/pooltime/commit/b59b4e817885538ecfc9e23a2e94f15deb6abf1a)), refs [#844](https://github.com/chrisjenx/pooltime/issues/844) [#763](https://github.com/chrisjenx/pooltime/issues/763)
* **fleet:** the rule tells sessions to read many GitHub runs only once ([#984](https://github.com/chrisjenx/pooltime/issues/984)) ([f7d3eb7](https://github.com/chrisjenx/pooltime/commit/f7d3eb796e563b9362ec1d0a3a68f7b624ac1f6b))
* **fleet:** what a clone or a move to the trash left when the agent ended in the middle goes too ([58ac152](https://github.com/chrisjenx/pooltime/commit/58ac1521184a3f3c762f22ef7c0c3c81225994fd))
* pooltime's writes to Claude Code's files aren't lost while it saves them ([#989](https://github.com/chrisjenx/pooltime/issues/989)) ([8fb923d](https://github.com/chrisjenx/pooltime/commit/8fb923da288a388695c2c54e3a4436c663098075)), refs [#983](https://github.com/chrisjenx/pooltime/issues/983)
* **sync:** a file kept when a machine joined is no longer deleted at the agent's next restart ([58ac152](https://github.com/chrisjenx/pooltime/commit/58ac1521184a3f3c762f22ef7c0c3c81225994fd))
* **sync:** a script made executable is so on every machine, and the bit no longer flips back and forth ([58ac152](https://github.com/chrisjenx/pooltime/commit/58ac1521184a3f3c762f22ef7c0c3c81225994fd))
* **sync:** the seed's files win also when its first try to send them failed ([58ac152](https://github.com/chrisjenx/pooltime/commit/58ac1521184a3f3c762f22ef7c0c3c81225994fd))
* **view:** a file path on an assistant's page opens its file ([#947](https://github.com/chrisjenx/pooltime/issues/947)) ([bc78bdf](https://github.com/chrisjenx/pooltime/commit/bc78bdf41f496861fac5b2b3fbc2a1325faf937b))
* **view:** small gaps: keys while a task is typed, a blip on opening, the window's title ([#912](https://github.com/chrisjenx/pooltime/issues/912)) ([a861cc5](https://github.com/chrisjenx/pooltime/commit/a861cc5445e29a2dcb8c3c64ec6cff92e811d9a7)), refs [#837](https://github.com/chrisjenx/pooltime/issues/837)

## [1.96.0](https://github.com/chrisjenx/pooltime/compare/v1.95.0...v1.96.0) (2027-01-01)


### Features

* **app:** pause an assistant or turn it off from the phone ([#929](https://github.com/chrisjenx/pooltime/issues/929)) ([a876a6c](https://github.com/chrisjenx/pooltime/commit/a876a6cbcd4c38afcff6399ef34f2d1969f6ef67))
* **view:** the answer page goes on to the next question that waits ([#932](https://github.com/chrisjenx/pooltime/issues/932)) ([c381e18](https://github.com/chrisjenx/pooltime/commit/c381e185e3505391bd6b0a1d1b2cb6a267f7a10c)), refs [#856](https://github.com/chrisjenx/pooltime/issues/856)


### Bug Fixes

* **fleet:** a session that does nothing no longer counts as waiting at a question ([#925](https://github.com/chrisjenx/pooltime/issues/925)) ([7fd6f15](https://github.com/chrisjenx/pooltime/commit/7fd6f159aa2b2991983d91e8a6b4c35bed255326))
* **fleet:** looking up pull requests stays free in a busy repository ([#931](https://github.com/chrisjenx/pooltime/issues/931)) ([20ac906](https://github.com/chrisjenx/pooltime/commit/20ac9064458ed02453d936ed40ec74f177d186e4))
* **fleet:** the cleanup no longer loses work that git overlooks, or that comes up right before a removal ([#909](https://github.com/chrisjenx/pooltime/issues/909)) ([d35d3d7](https://github.com/chrisjenx/pooltime/commit/d35d3d7282d5e6baf428fa44ae469cb9cd8762a5)), refs [#907](https://github.com/chrisjenx/pooltime/issues/907)
* **fleet:** the list and conversations follow the new server after the pool restarts ([#921](https://github.com/chrisjenx/pooltime/issues/921)) ([87071ff](https://github.com/chrisjenx/pooltime/commit/87071ff86eaca9ae30344fe5d5802bf954e041d2)), refs [#916](https://github.com/chrisjenx/pooltime/issues/916)
* usage of a short journal, repeated billing alerts and Codex's cached tokens on an account's card ([#903](https://github.com/chrisjenx/pooltime/issues/903)) ([24cdc4c](https://github.com/chrisjenx/pooltime/commit/24cdc4c69ef4f1af2bfe8c6c50046f096e702ab8)), refs [#808](https://github.com/chrisjenx/pooltime/issues/808) [#815](https://github.com/chrisjenx/pooltime/issues/815) [#816](https://github.com/chrisjenx/pooltime/issues/816)

## [1.95.0](https://github.com/chrisjenx/pooltime/compare/v1.94.0...v1.95.0) (2027-01-01)


### Features

* **view:** → on a closed question or request opens it, the next one goes into its session ([#875](https://github.com/chrisjenx/pooltime/issues/875)) ([75da582](https://github.com/chrisjenx/pooltime/commit/75da582253fecd800aa8b4a757e2d7a846f424f3))
* **view:** a session's whole question on an assistant's page, answered there ([#897](https://github.com/chrisjenx/pooltime/issues/897)) ([ad1b9cc](https://github.com/chrisjenx/pooltime/commit/ad1b9ccb021c762e49ba630735ff167e6e1c92d1))


### Bug Fixes

* **fleet:** a notification on your phone goes once it is over, also after an update or restart of the server ([924eb14](https://github.com/chrisjenx/pooltime/commit/924eb14164868919a60b2113f7a99ae28aa34493))
* **fleet:** a session that forgot to take its "Needs you" down is told so, once, after you wrote to it ([d016469](https://github.com/chrisjenx/pooltime/commit/d01646950fe2d55aada857d3e8fa813e8e2d2d01))
* **fleet:** sessions and assistants are told how to write a job and to start it on a small model ([#919](https://github.com/chrisjenx/pooltime/issues/919)) ([082a97e](https://github.com/chrisjenx/pooltime/commit/082a97e76da618fd74d1eafee7c4f14de88f2e93))
* **fleet:** what a session wrote is no second question beside the one on its assistant's list ([0992c94](https://github.com/chrisjenx/pooltime/commit/0992c9443dd13175601e96d1e4f872adff5579f5))
* **pool:** a passing sign-in refresh failure no longer makes Claude Code ask to sign in ([#894](https://github.com/chrisjenx/pooltime/issues/894)) ([66d81b8](https://github.com/chrisjenx/pooltime/commit/66d81b8bb0e96447d403a2654f033db889a8557c)), refs [#810](https://github.com/chrisjenx/pooltime/issues/810)
* **pool:** an ended sign-in no longer hides that another account only waits for its limit ([#905](https://github.com/chrisjenx/pooltime/issues/905)) ([96af01b](https://github.com/chrisjenx/pooltime/commit/96af01b8b723297b77b0a49f0b56c98064644b7a))
* **view:** ← held down on an assistant's page goes back one step only ([#895](https://github.com/chrisjenx/pooltime/issues/895)) ([e96b8e9](https://github.com/chrisjenx/pooltime/commit/e96b8e949844c2c2e47b9b275d9f7a8c76258b17))
* **view:** a file path broken over lines in a question is one link to the whole file ([#893](https://github.com/chrisjenx/pooltime/issues/893)) ([365d2b2](https://github.com/chrisjenx/pooltime/commit/365d2b2af2853f6cda8d90713de9698dbdb76b2a))
* **view:** opt+p switches the profile, so a task can start with p ([#904](https://github.com/chrisjenx/pooltime/issues/904)) ([070c88e](https://github.com/chrisjenx/pooltime/commit/070c88e04716b42401c06091b97a64d1c9f26fb4)), refs [#836](https://github.com/chrisjenx/pooltime/issues/836)

## [1.94.0](https://github.com/chrisjenx/pooltime/compare/v1.93.0...v1.94.0) (2027-01-01)


### Features

* **fleet:** one state for each request of an assistant's list, and a press that closes a finished one ([#807](https://github.com/chrisjenx/pooltime/issues/807)) ([6f31454](https://github.com/chrisjenx/pooltime/commit/6f314541b231704fece291fd796a1db5279addd6))
* **view:** an answer goes at once, and a finished request is closed with one key ([#850](https://github.com/chrisjenx/pooltime/issues/850)) ([02b199c](https://github.com/chrisjenx/pooltime/commit/02b199ccfc4f81969cda7f7cd395a83334460e1b))
* **view:** an assistant's page shows each request once, by what happens with it ([#835](https://github.com/chrisjenx/pooltime/issues/835)) ([66ad238](https://github.com/chrisjenx/pooltime/commit/66ad23860477513ebf8dd2611d5222abed91ae43))
* **view:** an assistant's settings and sessions have a page of their own ([#809](https://github.com/chrisjenx/pooltime/issues/809)) ([240e3b4](https://github.com/chrisjenx/pooltime/commit/240e3b4f6ef18d7b68c33ce4f80e3e976a2530bc))


### Bug Fixes

* **fleet:** "Needs you" for a script goes soon after the script ended ([133b60c](https://github.com/chrisjenx/pooltime/commit/133b60cd2f4be0bbb8f9fd7a550b60f9bdad4ba1))
* **fleet:** "Needs you" on an assistant goes within seconds once it is over ([133b60c](https://github.com/chrisjenx/pooltime/commit/133b60cd2f4be0bbb8f9fd7a550b60f9bdad4ba1))
* **fleet:** a move no longer waits 10 minutes and fails when Claude Code never notes that the session is done ([411717b](https://github.com/chrisjenx/pooltime/commit/411717b7bbf3f5ec366bcd4fadfad3f0221fce21))
* **fleet:** a session made read-only right after its start stays so ([#852](https://github.com/chrisjenx/pooltime/issues/852)) ([2936374](https://github.com/chrisjenx/pooltime/commit/29363748fe7ff10967a0482bfa532ce3ebe99f30))
* **fleet:** a session that was moved, or resumed after a power cut, gets its first message also when its process crashed before it had read it ([411717b](https://github.com/chrisjenx/pooltime/commit/411717b7bbf3f5ec366bcd4fadfad3f0221fce21))
* **fleet:** an answer that arrived is no longer reported as unsure ([#889](https://github.com/chrisjenx/pooltime/issues/889)) ([2849689](https://github.com/chrisjenx/pooltime/commit/2849689afc5196d696a49e19c1999067286b32ce))
* **fleet:** an assistant that works is no longer said not to react to its news ([133b60c](https://github.com/chrisjenx/pooltime/commit/133b60cd2f4be0bbb8f9fd7a550b60f9bdad4ba1))
* **fleet:** sessions no longer use up GitHub's hourly limits ([#886](https://github.com/chrisjenx/pooltime/issues/886)) ([33b97f5](https://github.com/chrisjenx/pooltime/commit/33b97f5192543c47369b2ecca2a79e1145c111c1))

## [1.93.0](https://github.com/chrisjenx/pooltime/compare/v1.92.0...v1.93.0) (2027-01-01)


### Features

* your phone alerts once for what waits for you at an assistant ([#806](https://github.com/chrisjenx/pooltime/issues/806)) ([ba70748](https://github.com/chrisjenx/pooltime/commit/ba7074821661909ec858360651671c0d472d696e)), refs [#798](https://github.com/chrisjenx/pooltime/issues/798)


### Bug Fixes

* **accounts:** `accounts login --code`, which could never work, says so at once instead of waiting for a browser ([303cf9e](https://github.com/chrisjenx/pooltime/commit/303cf9e5f08e3b71a6899a55ee10258d96114b3c))
* **accounts:** a new account or sign-in never writes over an account folder that is already there ([7836471](https://github.com/chrisjenx/pooltime/commit/7836471739b71430046760960eb964006f4b9c3a))
* **accounts:** a restart of the pool no longer alerts again for an account that already needed a login ([7836471](https://github.com/chrisjenx/pooltime/commit/7836471739b71430046760960eb964006f4b9c3a))
* **accounts:** two changes of an account's priority or weight at the same time are both kept ([7836471](https://github.com/chrisjenx/pooltime/commit/7836471739b71430046760960eb964006f4b9c3a))
* **alerts:** an alert is not repeated each day when the journal is kept for a few days only ([7836471](https://github.com/chrisjenx/pooltime/commit/7836471739b71430046760960eb964006f4b9c3a))
* **app:** a folded question or plan stays folded after the app was closed in the background ([17495f3](https://github.com/chrisjenx/pooltime/commit/17495f3b37e2223203818d258e093c43d3c52377))
* **app:** a new question never starts with the last one's picks, and an answer goes only to the question it was given for ([17495f3](https://github.com/chrisjenx/pooltime/commit/17495f3b37e2223203818d258e093c43d3c52377))
* **app:** a new session's prompt keeps its line breaks, and only the pictures the form shows are sent ([c501198](https://github.com/chrisjenx/pooltime/commit/c5011987eb92758ae7252de0ef4a92ef4ac371fc))
* **app:** a plan that is too long for the phone says that its end is missing ([a7a31b1](https://github.com/chrisjenx/pooltime/commit/a7a31b146d7c6561e774579de76bccdac39b74aa))
* **app:** a turned phone keeps your place in a conversation, a video and a page, and leaves the keyboard down ([c501198](https://github.com/chrisjenx/pooltime/commit/c5011987eb92758ae7252de0ef4a92ef4ac371fc))
* **app:** editing a chat message keeps the change to its pictures ([c501198](https://github.com/chrisjenx/pooltime/commit/c5011987eb92758ae7252de0ef4a92ef4ac371fc))
* **app:** no more crash from a suggestion left over after sending, or from several photos in a draft ([c501198](https://github.com/chrisjenx/pooltime/commit/c5011987eb92758ae7252de0ef4a92ef4ac371fc))
* **app:** no stray marks in the session list, no blank title, a readable hint in the QR scanner, and the pool's right percent and time ([a7a31b1](https://github.com/chrisjenx/pooltime/commit/a7a31b146d7c6561e774579de76bccdac39b74aa))
* **app:** notifications switched off while offline stay off ([c501198](https://github.com/chrisjenx/pooltime/commit/c5011987eb92758ae7252de0ef4a92ef4ac371fc))
* **app:** opening a session no longer closes the app while a message you sent there is still on its way ([17495f3](https://github.com/chrisjenx/pooltime/commit/17495f3b37e2223203818d258e093c43d3c52377))
* **app:** photos are sent the right way up ([c501198](https://github.com/chrisjenx/pooltime/commit/c5011987eb92758ae7252de0ef4a92ef4ac371fc))
* **app:** setting up an assistant copes with lost answers and starting again ([c501198](https://github.com/chrisjenx/pooltime/commit/c5011987eb92758ae7252de0ef4a92ef4ac371fc))
* **app:** struck out text, addresses in brackets and entities in messages read as meant ([a7a31b1](https://github.com/chrisjenx/pooltime/commit/a7a31b146d7c6561e774579de76bccdac39b74aa))
* **app:** tables, code and links in messages read as written ([c501198](https://github.com/chrisjenx/pooltime/commit/c5011987eb92758ae7252de0ef4a92ef4ac371fc))
* **app:** the session list's search stays visible after opening a session ([c501198](https://github.com/chrisjenx/pooltime/commit/c5011987eb92758ae7252de0ef4a92ef4ac371fc))
* **app:** what you typed about a plan stays when the phone is turned ([15257a4](https://github.com/chrisjenx/pooltime/commit/15257a40cf35c897275910fb3d1df2bf9e5fbe26))
* **app:** what you typed about a plan stays when you leave the session, its machine is away or a permission prompt comes up ([17495f3](https://github.com/chrisjenx/pooltime/commit/17495f3b37e2223203818d258e093c43d3c52377))
* **cli:** `--until` with a time too far away is refused instead of crashing ([7836471](https://github.com/chrisjenx/pooltime/commit/7836471739b71430046760960eb964006f4b9c3a))
* **cli:** a broken config file is no longer quoted in errors, which could print the pool's key ([303cf9e](https://github.com/chrisjenx/pooltime/commit/303cf9e5f08e3b71a6899a55ee10258d96114b3c))
* **cli:** a command piped into `head` ends quietly instead of with a crash message ([303cf9e](https://github.com/chrisjenx/pooltime/commit/303cf9e5f08e3b71a6899a55ee10258d96114b3c))
* **cli:** missing set-up, unknown names and missing options are said in plain words, with what to do ([303cf9e](https://github.com/chrisjenx/pooltime/commit/303cf9e5f08e3b71a6899a55ee10258d96114b3c))
* **connect:** a pool's name that this computer can't resolve is told from a pool that is down ([#756](https://github.com/chrisjenx/pooltime/issues/756)) ([303cf9e](https://github.com/chrisjenx/pooltime/commit/303cf9e5f08e3b71a6899a55ee10258d96114b3c))
* **doctor:** no more false warnings about the clock and about relay errors that are over ([#629](https://github.com/chrisjenx/pooltime/issues/629)) ([303cf9e](https://github.com/chrisjenx/pooltime/commit/303cf9e5f08e3b71a6899a55ee10258d96114b3c))
* fleet tokens, client keys and join codes are masked in logs and errors ([#678](https://github.com/chrisjenx/pooltime/issues/678)) ([303cf9e](https://github.com/chrisjenx/pooltime/commit/303cf9e5f08e3b71a6899a55ee10258d96114b3c))
* **fleet:** `agent cleanup --dry-run` says how large each conversation is and when it goes ([#649](https://github.com/chrisjenx/pooltime/issues/649)) ([303cf9e](https://github.com/chrisjenx/pooltime/commit/303cf9e5f08e3b71a6899a55ee10258d96114b3c))
* **fleet:** a gentle restart of the server no longer makes every agent log a failed command poll ([7836471](https://github.com/chrisjenx/pooltime/commit/7836471739b71430046760960eb964006f4b9c3a))
* **fleet:** a move no longer waits 90 seconds after the session gave its handover ([#804](https://github.com/chrisjenx/pooltime/issues/804)) ([6280938](https://github.com/chrisjenx/pooltime/commit/628093804fc70979d7bb8412d5acb1f872f0bdc1))
* **fleet:** a reply wakes a session whose worktree is gone, and isn't lost while its session starts ([#819](https://github.com/chrisjenx/pooltime/issues/819)) ([31a8517](https://github.com/chrisjenx/pooltime/commit/31a8517c404b292a61cb151a68fd6b81ec8a7ad4))
* **fleet:** a server that stops while it takes over a sign-in no longer loses it ([#797](https://github.com/chrisjenx/pooltime/issues/797)) ([6727e01](https://github.com/chrisjenx/pooltime/commit/6727e019262da4c2d7a382061077bd3aeda30c7b))
* **fleet:** sessions that waited for a pull request's checks remove their event subscription ([#735](https://github.com/chrisjenx/pooltime/issues/735)) ([303cf9e](https://github.com/chrisjenx/pooltime/commit/303cf9e5f08e3b71a6899a55ee10258d96114b3c))
* **fleet:** the machine set-up script names the right power settings ([#645](https://github.com/chrisjenx/pooltime/issues/645)) ([303cf9e](https://github.com/chrisjenx/pooltime/commit/303cf9e5f08e3b71a6899a55ee10258d96114b3c))
* **keys:** `keys add` says that the key works for Claude Code only ([303cf9e](https://github.com/chrisjenx/pooltime/commit/303cf9e5f08e3b71a6899a55ee10258d96114b3c))
* **keys:** an error for a client key no longer names the pool's account ([7836471](https://github.com/chrisjenx/pooltime/commit/7836471739b71430046760960eb964006f4b9c3a))
* **plugins:** a plugin call no longer hangs after a closed connection, or when the call or its answer is too long ([303cf9e](https://github.com/chrisjenx/pooltime/commit/303cf9e5f08e3b71a6899a55ee10258d96114b3c))
* **slack:** replies with a file count, and a rate limit isn't taken for a rejected token ([303cf9e](https://github.com/chrisjenx/pooltime/commit/303cf9e5f08e3b71a6899a55ee10258d96114b3c))
* **usage:** a project that was not used for long is known by its name again with its next request ([7836471](https://github.com/chrisjenx/pooltime/commit/7836471739b71430046760960eb964006f4b9c3a))
* **usage:** Codex's cached tokens no longer count twice in the usage by project and by key ([7836471](https://github.com/chrisjenx/pooltime/commit/7836471739b71430046760960eb964006f4b9c3a))
* **view:** a fleet server that can't be reached is said in plain words ([1c78826](https://github.com/chrisjenx/pooltime/commit/1c78826aeb8575005cee9d37e3ecd63d5e519880))
* **view:** a long name shows the part that you are changing ([9603755](https://github.com/chrisjenx/pooltime/commit/96037550c395c6bcf4ffdf99bca3bb267036040a))
* **view:** a long paste into a busy session no longer blocks it, and its keys work with Caps Lock on ([9603755](https://github.com/chrisjenx/pooltime/commit/96037550c395c6bcf4ffdf99bca3bb267036040a))
* **view:** a session that is still starting says so instead of failing with an odd error, and a task whose start fails late comes back ([9603755](https://github.com/chrisjenx/pooltime/commit/96037550c395c6bcf4ffdf99bca3bb267036040a))
* **view:** a task keeps its line breaks and indents, typed or pasted ([9603755](https://github.com/chrisjenx/pooltime/commit/96037550c395c6bcf4ffdf99bca3bb267036040a))
* **view:** an answer given in the browser goes at once, and the open view shows it ([#818](https://github.com/chrisjenx/pooltime/issues/818)) ([b16d492](https://github.com/chrisjenx/pooltime/commit/b16d492e2084a3abed384ceec05ba51230c92722))
* **view:** an answered question leaves the assistant's page by itself ([#799](https://github.com/chrisjenx/pooltime/issues/799)) ([a7c04bd](https://github.com/chrisjenx/pooltime/commit/a7c04bdbd76e7157cb4505d858979c417dc87d24))
* **view:** an assistant's row turns amber and says what of its list waits for you ([#802](https://github.com/chrisjenx/pooltime/issues/802)) ([a3d5aa2](https://github.com/chrisjenx/pooltime/commit/a3d5aa2ef0a4febc7bf362d81cdf72830a713d6c))
* **view:** an empty list, the list by folder and the notice of a lost connection say only what is true and useful ([1c78826](https://github.com/chrisjenx/pooltime/commit/1c78826aeb8575005cee9d37e3ecd63d5e519880))
* **view:** ctrl+c clears a reply, the find box and a name too ([9603755](https://github.com/chrisjenx/pooltime/commit/96037550c395c6bcf4ffdf99bca3bb267036040a))
* **view:** links to a line of a file open there ([9603755](https://github.com/chrisjenx/pooltime/commit/96037550c395c6bcf4ffdf99bca3bb267036040a))
* **view:** opt+a makes a paused assistant's session yours ([9603755](https://github.com/chrisjenx/pooltime/commit/96037550c395c6bcf4ffdf99bca3bb267036040a))
* **view:** opt+up and opt+down on an assistant's page jump from group to group, as in the session list ([#800](https://github.com/chrisjenx/pooltime/issues/800)) ([14e0028](https://github.com/chrisjenx/pooltime/commit/14e0028c899998aabcbc6a92daed3464f83f2034))
* **view:** rows, replies and the prompt stay in line with wide characters and emoji ([9603755](https://github.com/chrisjenx/pooltime/commit/96037550c395c6bcf4ffdf99bca3bb267036040a))
* **view:** s: in the find box finds every state ([9603755](https://github.com/chrisjenx/pooltime/commit/96037550c395c6bcf4ffdf99bca3bb267036040a))
* **view:** the choice stays in sight in a low window, and a repo written out is the one that enter takes ([9603755](https://github.com/chrisjenx/pooltime/commit/96037550c395c6bcf4ffdf99bca3bb267036040a))
* **view:** the list of keys shows whole in a narrow window ([1c78826](https://github.com/chrisjenx/pooltime/commit/1c78826aeb8575005cee9d37e3ecd63d5e519880))
* **view:** the machines screen wraps its lines in a narrow window instead of cutting them ([1c78826](https://github.com/chrisjenx/pooltime/commit/1c78826aeb8575005cee9d37e3ecd63d5e519880))
* **view:** what a machine refuses, or can't get while it is offline, is no longer shown as done ([9603755](https://github.com/chrisjenx/pooltime/commit/96037550c395c6bcf4ffdf99bca3bb267036040a))
* **web:** "Errors only", the mapping switch and the account search take effect at once ([7836471](https://github.com/chrisjenx/pooltime/commit/7836471739b71430046760960eb964006f4b9c3a))
* **web:** "Saved" and "Loading…" show only when that is so ([9a8f6fd](https://github.com/chrisjenx/pooltime/commit/9a8f6fd0f5db39efadd1c08bd1ede78c3ea9663f))
* **web:** button text is easier to read in the dark theme ([9a8f6fd](https://github.com/chrisjenx/pooltime/commit/9a8f6fd0f5db39efadd1c08bd1ede78c3ea9663f))
* **web:** the banner, the lists and the tables no longer squeeze their text on a phone ([9a8f6fd](https://github.com/chrisjenx/pooltime/commit/9a8f6fd0f5db39efadd1c08bd1ede78c3ea9663f))
* **web:** the dashboard fits phones and narrow windows ([9a8f6fd](https://github.com/chrisjenx/pooltime/commit/9a8f6fd0f5db39efadd1c08bd1ede78c3ea9663f))
* **web:** the dashboard keeps the chosen order, the focus, a selection and a scrolled table while it refreshes ([7836471](https://github.com/chrisjenx/pooltime/commit/7836471739b71430046760960eb964006f4b9c3a))
* **web:** the dashboard says when the pool does not answer or the session ended, and slow parts no longer hold back the accounts ([7836471](https://github.com/chrisjenx/pooltime/commit/7836471739b71430046760960eb964006f4b9c3a))
* **web:** the re-login dialog no longer says that a sign-in failed when it was saved ([7836471](https://github.com/chrisjenx/pooltime/commit/7836471739b71430046760960eb964006f4b9c3a))
* **web:** times of another day have their date, and an account that cannot be used shows no usage in any view ([9a8f6fd](https://github.com/chrisjenx/pooltime/commit/9a8f6fd0f5db39efadd1c08bd1ede78c3ea9663f))

## [1.92.0](https://github.com/chrisjenx/pooltime/compare/v1.91.0...v1.92.0) (2027-01-01)


### Features

* **app:** an assistant is set up and approved from the phone ([#786](https://github.com/chrisjenx/pooltime/issues/786)) ([5736936](https://github.com/chrisjenx/pooltime/commit/5736936a4d892ff51dede4e82c91f0ecdd0a0b1c))
* **view:** an assistant is paused or turned off from one box, and a paused one's sessions ask you ([#782](https://github.com/chrisjenx/pooltime/issues/782)) ([db6321f](https://github.com/chrisjenx/pooltime/commit/db6321f32b2b564f65baf56faefe54807725e92c))


### Bug Fixes

* **view:** a completed session whose worktree is gone opens in its project, and why one can't open is said whole ([#781](https://github.com/chrisjenx/pooltime/issues/781)) ([b02a679](https://github.com/chrisjenx/pooltime/commit/b02a679b4ec7acd76e0ae3313bac3b994998bbe7))
* **view:** a take-over says who passes your own stages, and how to open the list's page ([#785](https://github.com/chrisjenx/pooltime/issues/785)) ([bb98b03](https://github.com/chrisjenx/pooltime/commit/bb98b03751770449a2ca5ec8e92b2d1e65aadd46))
* **view:** the left arrow leads back from an assistant's page to the sessions ([#796](https://github.com/chrisjenx/pooltime/issues/796)) ([cd6e528](https://github.com/chrisjenx/pooltime/commit/cd6e5280f45a76a98a7654852ba61bb85cdc3a67))

## [1.91.0](https://github.com/chrisjenx/pooltime/compare/v1.90.0...v1.91.0) (2027-01-01)


### Features

* **app:** your assistants' questions and how far everything is, without opening a chat ([#770](https://github.com/chrisjenx/pooltime/issues/770)) ([fe457a0](https://github.com/chrisjenx/pooltime/commit/fe457a0f307c1878fcf0cf833c2e76eb431e8217))
* **app:** your own words are the last answer to a question, and the chat stays in reach while you type ([#768](https://github.com/chrisjenx/pooltime/issues/768)) ([71814eb](https://github.com/chrisjenx/pooltime/commit/71814ebbdde80098c4199a77e1b09a6016278051))
* **view:** an assistant is found on top of the session list, and set up with one key ([#747](https://github.com/chrisjenx/pooltime/issues/747)) ([60af928](https://github.com/chrisjenx/pooltime/commit/60af928ffa3782d5da03df57700a1f2d07924601))


### Bug Fixes

* **app:** opening an assistant's session no longer crashes now and then ([#773](https://github.com/chrisjenx/pooltime/issues/773)) ([7730fbc](https://github.com/chrisjenx/pooltime/commit/7730fbc2ed74db592df71f8e97ea853a3c5bc312))
* **view:** a question whose message was kept only as a summary has that summary ([#766](https://github.com/chrisjenx/pooltime/issues/766)) ([8e02c1e](https://github.com/chrisjenx/pooltime/commit/8e02c1e346e9ad86bf93e70bebfa6504f53c3684))

## [1.90.0](https://github.com/chrisjenx/pooltime/compare/v1.89.0...v1.90.0) (2027-01-01)


### Features

* **app:** the app reads the assistants' lists, and answers wait for the connection ([#758](https://github.com/chrisjenx/pooltime/issues/758)) ([4f16d66](https://github.com/chrisjenx/pooltime/commit/4f16d6655d2e2f4a200ad715ef61662de6f83c4d))
* **view:** one command starts the assistant of a list that was taken over ([#745](https://github.com/chrisjenx/pooltime/issues/745)) ([49efacf](https://github.com/chrisjenx/pooltime/commit/49efacfbb98ab24bb47e8f6c499da066a9066acc))

## [1.89.0](https://github.com/chrisjenx/pooltime/compare/v1.88.0...v1.89.0) (2027-01-01)


### Features

* **app:** an answer to what a session asked in its text goes straight to it, as its owner's own ([#725](https://github.com/chrisjenx/pooltime/issues/725)) ([705e588](https://github.com/chrisjenx/pooltime/commit/705e5880b39da7450495f1f57b404e782766deeb))
* **app:** each release carries the phone app, signed with its own key ([#739](https://github.com/chrisjenx/pooltime/issues/739)) ([49a3c70](https://github.com/chrisjenx/pooltime/commit/49a3c7059aa0e63b5dbf200430f4c8facd14e134))
* **app:** the app offers its own updates, and installs them on a tap ([#741](https://github.com/chrisjenx/pooltime/issues/741)) ([c04fe38](https://github.com/chrisjenx/pooltime/commit/c04fe382d1c4406b8bed0cda15e8da122af3bb9b))
* **fleet:** a script that an assistant proposes is checked before its owner is asked ([#730](https://github.com/chrisjenx/pooltime/issues/730)) ([a468596](https://github.com/chrisjenx/pooltime/commit/a4685962f23a4902ca159070b0d8c530af1af6d2))
* **fleet:** sessions ask questions that can be answered from what stands in them ([#729](https://github.com/chrisjenx/pooltime/issues/729)) ([0662ee7](https://github.com/chrisjenx/pooltime/commit/0662ee7c056a425f8f1dca49761b729daa345f97))
* **fleet:** the fleet server hands phones the app of its own release ([#740](https://github.com/chrisjenx/pooltime/issues/740)) ([67294a7](https://github.com/chrisjenx/pooltime/commit/67294a754bce466cd14ad13d34034712b044a15a))
* **view:** a machine that is slow to respond says so, and why ([#722](https://github.com/chrisjenx/pooltime/issues/722)) ([f9a65d1](https://github.com/chrisjenx/pooltime/commit/f9a65d1ca431e7f4686261ef22ceb63c846f9aed))
* **view:** a question is answered on its page in the browser, with pasted pictures ([#736](https://github.com/chrisjenx/pooltime/issues/736)) ([b4d1e2c](https://github.com/chrisjenx/pooltime/commit/b4d1e2c9a1edeeb1c1108512232a410b95d75059))
* **view:** a session's question on an assistant's page has the message that belongs to it ([#727](https://github.com/chrisjenx/pooltime/issues/727)) ([e338fee](https://github.com/chrisjenx/pooltime/commit/e338fee8278655059f20cc318a10f924f97fba58))
* **view:** an assistant's set-up is read, changed and approved in the terminal ([#737](https://github.com/chrisjenx/pooltime/issues/737)) ([487c419](https://github.com/chrisjenx/pooltime/commit/487c419021a065bd3956214ad641e76588cc4c2b))
* **view:** how much an assistant decides is seen and set on its page ([#726](https://github.com/chrisjenx/pooltime/issues/726)) ([618b3a8](https://github.com/chrisjenx/pooltime/commit/618b3a8ec2c2ba5a57f46cf8c961b551e415e5bd))
* **view:** other sessions' questions and permission prompts are answered on an assistant's page ([#691](https://github.com/chrisjenx/pooltime/issues/691)) ([7d48a75](https://github.com/chrisjenx/pooltime/commit/7d48a75275de42397e1f47d7be752dbcbbb97983))
* **view:** the owner says yes or no to a script their assistant proposes ([#738](https://github.com/chrisjenx/pooltime/issues/738)) ([db6fd62](https://github.com/chrisjenx/pooltime/commit/db6fd62ab19b452fb34852ee031b9a5d363deb3d))


### Bug Fixes

* **cli:** a remote pool whose name doesn't resolve says which setting and why ([#746](https://github.com/chrisjenx/pooltime/issues/746)) ([0e8d711](https://github.com/chrisjenx/pooltime/commit/0e8d711088cbcf434827de2b34e9d855858d781d))
* **fleet:** a finished move no longer goes back a step when the agent starts again ([#750](https://github.com/chrisjenx/pooltime/issues/750)) ([7e2fff6](https://github.com/chrisjenx/pooltime/commit/7e2fff601aeee80e38a4c8665db22559e5e2c172))
* **fleet:** a session put to sleep while its command ran on goes on once that is over ([#724](https://github.com/chrisjenx/pooltime/issues/724)) ([5402c1f](https://github.com/chrisjenx/pooltime/commit/5402c1fd3187c5510c54d7431ec552366b973d21))

## [1.88.0](https://github.com/chrisjenx/pooltime/compare/v1.87.0...v1.88.0) (2026-12-31)


### Features

* **fleet:** a stage of a request passes by a check, not by a session's word ([#701](https://github.com/chrisjenx/pooltime/issues/701)) ([a67dfa9](https://github.com/chrisjenx/pooltime/commit/a67dfa99e8904e77fce2dbf6b7e8ebafe712f86a))
* **fleet:** a try-out assistant's list can be taken over into pooltime ([#704](https://github.com/chrisjenx/pooltime/issues/704)) ([4abc06b](https://github.com/chrisjenx/pooltime/commit/4abc06bb9c13dab6dde778efc582d8cd227abe70))
* **fleet:** an answer on a board goes straight to the session that asked ([#666](https://github.com/chrisjenx/pooltime/issues/666)) ([3d2d2a5](https://github.com/chrisjenx/pooltime/commit/3d2d2a516b565730bc5810730019b94918ed6747))
* **fleet:** an assistant closes a question that is over, and its session goes on ([#702](https://github.com/chrisjenx/pooltime/issues/702)) ([c93eaf1](https://github.com/chrisjenx/pooltime/commit/c93eaf101471b78cd317e4882a2c2ac5ebc8806b))
* **fleet:** an assistant decides only as far as its owner lets it ([#692](https://github.com/chrisjenx/pooltime/issues/692)) ([99b1610](https://github.com/chrisjenx/pooltime/commit/99b1610c5db711c14336bcb09c402f6dda73961c))
* **fleet:** an assistant follows up what stands still, and leaves it for the morning at night ([#697](https://github.com/chrisjenx/pooltime/issues/697)) ([98258e6](https://github.com/chrisjenx/pooltime/commit/98258e6d494ab2eb015eb098d6890c4f493acff9))
* **fleet:** an assistant hears of pull requests that nobody goes on with ([#699](https://github.com/chrisjenx/pooltime/issues/699)) ([a3f6033](https://github.com/chrisjenx/pooltime/commit/a3f6033f339eb0ca205b0005fa821e9b156ad57f))
* **fleet:** an assistant is told what happened, and woken for it ([#693](https://github.com/chrisjenx/pooltime/issues/693)) ([412ce50](https://github.com/chrisjenx/pooltime/commit/412ce5003de70ea2f35ebef12cf714c8be8a6857))
* **fleet:** an assistant knows what each session is for, and hears when one leaves that ([#696](https://github.com/chrisjenx/pooltime/issues/696)) ([577f408](https://github.com/chrisjenx/pooltime/commit/577f4082bdd4e82cce408bb5a80ef5351f327971))
* **fleet:** an assistant works on its list with tools of its own ([#687](https://github.com/chrisjenx/pooltime/issues/687)) ([2a60079](https://github.com/chrisjenx/pooltime/commit/2a600799ee090a4deb59105b61a91d21a1acb10b))
* **fleet:** the fleet server can keep an assistant's list ([#676](https://github.com/chrisjenx/pooltime/issues/676)) ([3f24e8b](https://github.com/chrisjenx/pooltime/commit/3f24e8bd196592aa9046f7950abcbb6c78c3a3d2))
* **fleet:** the server can set up a project's assistant that only reads until its owner's yes ([#710](https://github.com/chrisjenx/pooltime/issues/710)) ([afb183c](https://github.com/chrisjenx/pooltime/commit/afb183c4fd49b2dbf2d2d3d4108072f1513d57d7))
* **fleet:** what the owner types reaches the assistant's list ([#688](https://github.com/chrisjenx/pooltime/issues/688)) ([cc030cc](https://github.com/chrisjenx/pooltime/commit/cc030cc0858766bd01fe2c2042b331b96ec27cfd))
* **view:** an assistant's list has a page, to answer, ask and add wishes on ([#689](https://github.com/chrisjenx/pooltime/issues/689)) ([805ead0](https://github.com/chrisjenx/pooltime/commit/805ead0f222b37217b47bbfa25d3fdce19b9aa49))


### Bug Fixes

* **fleet:** a hook stays beside its dialog while the job's file is being written ([#672](https://github.com/chrisjenx/pooltime/issues/672)) ([660596e](https://github.com/chrisjenx/pooltime/commit/660596e1ae51df58d95087e617cf0161ccd74f63))
* **fleet:** a question closed twice at once is closed for both ([#712](https://github.com/chrisjenx/pooltime/issues/712)) ([376bc54](https://github.com/chrisjenx/pooltime/commit/376bc54b6ec48b243bf64b3ae9b40a7a01d24738))
* **fleet:** a session that was just being resumed when the power went again goes on ([#705](https://github.com/chrisjenx/pooltime/issues/705)) ([0c025fd](https://github.com/chrisjenx/pooltime/commit/0c025fd7fe47845c7c8818eba3d0cc53ad4c6767))
* **fleet:** a worktree that no session has goes on the next cleanup run, not hours later ([#670](https://github.com/chrisjenx/pooltime/issues/670)) ([ac1013c](https://github.com/chrisjenx/pooltime/commit/ac1013c0f53ac8d6dea285e6264417c77c8a7af7))
* **sync:** a note moved into archive/ and a key's name in prose no longer raise a warning ([#681](https://github.com/chrisjenx/pooltime/issues/681)) ([8414274](https://github.com/chrisjenx/pooltime/commit/8414274ae7614454d19896287783369102ed917d))

## [1.87.0](https://github.com/chrisjenx/pooltime/compare/v1.86.0...v1.87.0) (2026-12-31)


### Features

* **app:** update the Android app from an APK linked in a chat, and save any file ([#654](https://github.com/chrisjenx/pooltime/issues/654)) ([7fa5766](https://github.com/chrisjenx/pooltime/commit/7fa5766b89f83735eddeabae4c2d4dca077f90d1)), refs [#614](https://github.com/chrisjenx/pooltime/issues/614)
* client keys show how much of a subscription they use ([#655](https://github.com/chrisjenx/pooltime/issues/655)) ([dacd135](https://github.com/chrisjenx/pooltime/commit/dacd1350661ce9d35cb771a28294b5a8c4f2aee2))
* **fleet:** machines in the server's own network connect to it directly ([#651](https://github.com/chrisjenx/pooltime/issues/651)) ([e60b4a6](https://github.com/chrisjenx/pooltime/commit/e60b4a68e1576c55abaab6fcf8a5558de4f94637))

## [1.86.0](https://github.com/chrisjenx/pooltime/compare/v1.85.1...v1.86.0) (2026-12-30)


### Features

* **app:** a question on For you and its choices share one scroll ([#622](https://github.com/chrisjenx/pooltime/issues/622)) ([658cb67](https://github.com/chrisjenx/pooltime/commit/658cb675906c5de20251da424c8b7f9049e8d63d))
* **app:** the machines sheet shows cpu, memory and what uses them ([#641](https://github.com/chrisjenx/pooltime/issues/641)) ([b7cbb8a](https://github.com/chrisjenx/pooltime/commit/b7cbb8aca7ebc749f74c7ae1ae81c031ffb7488a))


### Bug Fixes

* **fleet:** a plan is approved or sent back from the phone app and the view again ([#620](https://github.com/chrisjenx/pooltime/issues/620)) ([998917d](https://github.com/chrisjenx/pooltime/commit/998917d9bac28a1c55994f487344d0b5301e1003))
* **fleet:** doctor knows a Mac that starts when power is connected comes back ([#644](https://github.com/chrisjenx/pooltime/issues/644)) ([68206ca](https://github.com/chrisjenx/pooltime/commit/68206cab7a1f12feba6a9827c0dbd84c426337b8)), refs [#640](https://github.com/chrisjenx/pooltime/issues/640)
* **view:** the machines screen says what is wrong in plain words, once, with what to do ([#625](https://github.com/chrisjenx/pooltime/issues/625)) ([9e8a146](https://github.com/chrisjenx/pooltime/commit/9e8a146dd882034e941da5f42dc2a067fe97672d))

## [1.85.1](https://github.com/chrisjenx/pooltime/compare/v1.85.0...v1.85.1) (2026-12-30)


### Bug Fixes

* **cli:** pooltime keys works on a machine that has only an admin view ([#638](https://github.com/chrisjenx/pooltime/issues/638)) ([49299ae](https://github.com/chrisjenx/pooltime/commit/49299ae701b6736461b2394d4807aecbbec67481))

## [1.85.0](https://github.com/chrisjenx/pooltime/compare/v1.84.0...v1.85.0) (2026-12-30)


### Features

* client keys, so CI and scripts outside the fleet can use the pool ([#627](https://github.com/chrisjenx/pooltime/issues/627)) ([3951d5d](https://github.com/chrisjenx/pooltime/commit/3951d5df6a47da9ca8484aecf7304de6a54b77bb))
* **fleet:** the machines screen and the app show which sessions resumed after a restart ([#623](https://github.com/chrisjenx/pooltime/issues/623)) ([f70d20e](https://github.com/chrisjenx/pooltime/commit/f70d20e5db9ab74c878fd7105848890cd05d9e6a))

## [1.84.0](https://github.com/chrisjenx/pooltime/compare/v1.83.0...v1.84.0) (2026-12-30)


### Features

* **fleet:** sessions go on by themselves after a reboot or a power cut ([#618](https://github.com/chrisjenx/pooltime/issues/618)) ([101ecc1](https://github.com/chrisjenx/pooltime/commit/101ecc1d98696ee3edd314fbee34de9e5c80df0e))


### Bug Fixes

* **fleet:** an open question or permission prompt can still be answered after an hour, and after an update ([#610](https://github.com/chrisjenx/pooltime/issues/610)) ([fd3d1e3](https://github.com/chrisjenx/pooltime/commit/fd3d1e3e494d11060ff04bc4e1bb4356df82d1e4))
* **view:** a reply that was not delivered is back in its box, and none goes to a permission prompt ([#615](https://github.com/chrisjenx/pooltime/issues/615)) ([c5a4af6](https://github.com/chrisjenx/pooltime/commit/c5a4af67808cb2aeb77d5a78cb6ab4fd0ec2ca89))

## [1.83.0](https://github.com/chrisjenx/pooltime/compare/v1.82.0...v1.83.0) (2026-12-30)


### Features

* **fleet:** pooltime fleet rename-machine gives a machine another name and keeps its sessions ([#583](https://github.com/chrisjenx/pooltime/issues/583)) ([9b71628](https://github.com/chrisjenx/pooltime/commit/9b71628c42b0f63f92ff19af79c0f502a5e0b373))
* **fleet:** setting up a Mac asks whether it may use the fleet's secrets, and pooltime agent set --fleet-login changes it later ([#593](https://github.com/chrisjenx/pooltime/issues/593)) ([792847a](https://github.com/chrisjenx/pooltime/commit/792847af6189035c783ffa6281b41e3a9779a91b))


### Bug Fixes

* **app:** a command that asks for permission always has room to be read ([#597](https://github.com/chrisjenx/pooltime/issues/597)) ([a2546d0](https://github.com/chrisjenx/pooltime/commit/a2546d0f44852e848af07e789f9b550833d8092b))
* **app:** links in a question open, and only the sentence that asks is bold ([#603](https://github.com/chrisjenx/pooltime/issues/603)) ([b7c8c2f](https://github.com/chrisjenx/pooltime/commit/b7c8c2fac1b40285e035134c6baf733f8a1c7a70))
* **fleet:** a file of a session on another machine opens instead of "no file" ([#607](https://github.com/chrisjenx/pooltime/issues/607)) ([f143742](https://github.com/chrisjenx/pooltime/commit/f143742ddd02148f9dba4dd6038b872d27ded276))
* **fleet:** small leftovers of Allow and Deny in the agent and the view ([#596](https://github.com/chrisjenx/pooltime/issues/596)) ([4add872](https://github.com/chrisjenx/pooltime/commit/4add872ad20807cd825a0be544adf3feb39ba2ab))
* **view:** a reply stays with the session it was begun for, and never goes to one at a permission prompt ([#600](https://github.com/chrisjenx/pooltime/issues/600)) ([d4fcefa](https://github.com/chrisjenx/pooltime/commit/d4fcefa4e0d0bae037b5b2c8f16ddc6b4a97a063))

## [1.82.0](https://github.com/chrisjenx/pooltime/compare/v1.81.1...v1.82.0) (2026-12-30)


### Features

* **fleet:** automated sessions and assistants start on a light machine, builds stay off it ([#582](https://github.com/chrisjenx/pooltime/issues/582)) ([1f42a2a](https://github.com/chrisjenx/pooltime/commit/1f42a2aef846ecbdc1d8d0bb8c52f2c8a74b0c10))
* **fleet:** build output nothing wrote to for some hours goes, merged or not (build_output_hours) ([#584](https://github.com/chrisjenx/pooltime/issues/584)) ([b0c4d47](https://github.com/chrisjenx/pooltime/commit/b0c4d47317bde93da44e7a78db19c776e94b0f71))
* **fleet:** cleanup times for one machine, set on the fleet server (pooltime server cleanup) ([#591](https://github.com/chrisjenx/pooltime/issues/591)) ([9cae352](https://github.com/chrisjenx/pooltime/commit/9cae3524c75ac4f27d0f2e97c634a869feadd19b))
* **fleet:** pooltime fleet prompts counts which permission prompts come up in each project ([#577](https://github.com/chrisjenx/pooltime/issues/577)) ([13f6e05](https://github.com/chrisjenx/pooltime/commit/13f6e050da721717a7f9f2c567a2ac535998e64e))


### Bug Fixes

* **fleet:** a fleet_tag call with waiting_on never untags ([#590](https://github.com/chrisjenx/pooltime/issues/590)) ([d151e3b](https://github.com/chrisjenx/pooltime/commit/d151e3b51cdad7b96020026fabae0c663f931acd))
* **fleet:** a move's cleanup no longer fails on the lock of the stopped session ([#579](https://github.com/chrisjenx/pooltime/issues/579)) ([2917a95](https://github.com/chrisjenx/pooltime/commit/2917a9536e19e61368498efd4a320b31f3e2b7ab))
* **fleet:** a removed session no longer comes back as a row that can't be opened or removed ([#586](https://github.com/chrisjenx/pooltime/issues/586)) ([ab07e09](https://github.com/chrisjenx/pooltime/commit/ab07e0955575476ce752487e762a44f119c44552))

## [1.81.1](https://github.com/chrisjenx/pooltime/compare/v1.81.0...v1.81.1) (2026-12-29)


### Bug Fixes

* **fleet:** cache entries no longer push worktree removals out of the cleanup log ([#570](https://github.com/chrisjenx/pooltime/issues/570)) ([b85b6ea](https://github.com/chrisjenx/pooltime/commit/b85b6eae06a4901e1f290348bfc0928672031b4c))
* **fleet:** finished worktrees no longer stay for what tools left in them ([#571](https://github.com/chrisjenx/pooltime/issues/571)) ([f39f76e](https://github.com/chrisjenx/pooltime/commit/f39f76efd7720d70cdc920bb2546814e2a26da8f))

## [1.81.0](https://github.com/chrisjenx/pooltime/compare/v1.80.0...v1.81.0) (2026-12-29)


### Features

* **fleet:** cleanup removes old conversations of sessions that are gone and keeps their text ([#555](https://github.com/chrisjenx/pooltime/issues/555)) ([62f1689](https://github.com/chrisjenx/pooltime/commit/62f16895feedcf89135132d1da23b7997874d2f2))


### Bug Fixes

* **fleet:** a clone out of time leaves nothing behind, and an answer that waits says so at once ([#562](https://github.com/chrisjenx/pooltime/issues/562)) ([6caef9b](https://github.com/chrisjenx/pooltime/commit/6caef9b3807c94175ae93d9e45d3d52c59db6b85))
* **fleet:** a question that isn't in its session's transcript is shown and can be answered ([#565](https://github.com/chrisjenx/pooltime/issues/565)) ([87dc183](https://github.com/chrisjenx/pooltime/commit/87dc183c4909521162780c09d80ff28f4f938165))
* **fleet:** the permission-prompt hook uses no answer that nobody reads, and its tests no longer hang ([#561](https://github.com/chrisjenx/pooltime/issues/561)) ([c30fa63](https://github.com/chrisjenx/pooltime/commit/c30fa63323a7ca128406dbafb42a0d211538b1c4))

## [1.80.0](https://github.com/chrisjenx/pooltime/compare/v1.79.0...v1.80.0) (2026-12-29)


### Features

* a session's line says the last thing it told you, bright until you saw it ([#532](https://github.com/chrisjenx/pooltime/issues/532)) ([b85a19a](https://github.com/chrisjenx/pooltime/commit/b85a19a1c29c160b07d0ccc0988acbf386deaf31))
* **app:** allow or deny a session's permission prompt ([#504](https://github.com/chrisjenx/pooltime/issues/504)) ([7ed685d](https://github.com/chrisjenx/pooltime/commit/7ed685d718d701ce604f6916a98c88156adabbc2))
* **fleet:** a push says what the session needs, not only its name ([#547](https://github.com/chrisjenx/pooltime/issues/547)) ([a794ce4](https://github.com/chrisjenx/pooltime/commit/a794ce4a9944d29eca031b8fd26429d42fed88b6))
* **fleet:** a session is asked to go after 3 idle days instead of 7 ([#552](https://github.com/chrisjenx/pooltime/issues/552)) ([714b25f](https://github.com/chrisjenx/pooltime/commit/714b25fa0c64b444513cb08030f338d6eaac34bc))
* **fleet:** a session that did nothing for a week is asked to save its work and go ([#525](https://github.com/chrisjenx/pooltime/issues/525)) ([99e7843](https://github.com/chrisjenx/pooltime/commit/99e7843ca702dcbf779c5e36181b2d4af8a998dd))
* **fleet:** Allow and Deny a permission prompt in pooltime view ([#503](https://github.com/chrisjenx/pooltime/issues/503)) ([b030199](https://github.com/chrisjenx/pooltime/commit/b030199e86831c11d38cd96bdc981722c86fdf15))
* **fleet:** cleanup finds folders git no longer knows and projects anywhere on the machine ([#548](https://github.com/chrisjenx/pooltime/issues/548)) ([18b770c](https://github.com/chrisjenx/pooltime/commit/18b770c010b95fad5ef078637e01749072b1f600))
* **fleet:** cleanup takes old Kotlin/Native toolchains and downloads ([#549](https://github.com/chrisjenx/pooltime/issues/549)) ([33a43be](https://github.com/chrisjenx/pooltime/commit/33a43becf1eda66ee296b1c94313f9f6abbafcfa))
* **fleet:** cleanup takes the logs, scratch files and memory dumps that builds leave ([#539](https://github.com/chrisjenx/pooltime/issues/539)) ([1b24032](https://github.com/chrisjenx/pooltime/commit/1b2403227332f8c714f468773ac0fe4f393b5055))


### Bug Fixes

* **fleet:** a command that saves agent.toml no longer undoes another's change ([#527](https://github.com/chrisjenx/pooltime/issues/527)) ([d123af3](https://github.com/chrisjenx/pooltime/commit/d123af30a29ffa8ef16750053c33d7da745812e0))
* **fleet:** an Allow or Deny that the session took is no longer reported as not used ([#545](https://github.com/chrisjenx/pooltime/issues/545)) ([a819097](https://github.com/chrisjenx/pooltime/commit/a819097926ad2c5db063e4ef1f7da7546b2a80e7))
* **fleet:** an open question can still be answered after an update ([#537](https://github.com/chrisjenx/pooltime/issues/537)) ([281c7e5](https://github.com/chrisjenx/pooltime/commit/281c7e50ab0abaf2abca918c5500e716d43670db))
* **fleet:** dead worktrees no longer stay for weeks ([#538](https://github.com/chrisjenx/pooltime/issues/538)) ([a1a7585](https://github.com/chrisjenx/pooltime/commit/a1a7585c1b088e3372c42c873181991f951335aa))
* **fleet:** temp folder cleanup no longer stops while Xcode debugs ([#546](https://github.com/chrisjenx/pooltime/issues/546)) ([3fa6602](https://github.com/chrisjenx/pooltime/commit/3fa6602166629fa8294a62101c84cd643a6c37f1))
* **view:** an open view moves to the new version after an upgrade ([#529](https://github.com/chrisjenx/pooltime/issues/529)) ([ffc1559](https://github.com/chrisjenx/pooltime/commit/ffc1559355622f01752e1510b816d8aafc5e5401))

## [1.79.0](https://github.com/chrisjenx/pooltime/compare/v1.78.0...v1.79.0) (2026-12-29)


### Features

* **fleet:** a project's assistant hears of its abandoned worktrees ([#523](https://github.com/chrisjenx/pooltime/issues/523)) ([bada7bb](https://github.com/chrisjenx/pooltime/commit/bada7bbb6cc1859d73281ff7794fc21d4aff95de))
* **fleet:** sessions wait on GitHub's events instead of polling CI ([#528](https://github.com/chrisjenx/pooltime/issues/528)) ([713c9f9](https://github.com/chrisjenx/pooltime/commit/713c9f9bcba2e5216b476dcad2430791b2c5aaeb))


### Bug Fixes

* **fleet:** three tests no longer depend on how busy the machine is ([#531](https://github.com/chrisjenx/pooltime/issues/531)) ([347a6d0](https://github.com/chrisjenx/pooltime/commit/347a6d0037383f07ae431061051e301a3bf1c2d7))

## [1.78.0](https://github.com/chrisjenx/pooltime/compare/v1.77.0...v1.78.0) (2026-12-28)


### Features

* **app:** a question on another session's board is asked there, once ([#478](https://github.com/chrisjenx/pooltime/issues/478)) ([a142cdd](https://github.com/chrisjenx/pooltime/commit/a142cdd094367102ea3c3cc231c5dc89c6909fbc))
* **fleet:** finished worktrees go in every project, and those no session has go within hours ([#519](https://github.com/chrisjenx/pooltime/issues/519)) ([d78475c](https://github.com/chrisjenx/pooltime/commit/d78475c334c6c6a52b29f1a15456a18df4556d43))
* **fleet:** pooltime agent set turns on the answers to permission prompts ([#508](https://github.com/chrisjenx/pooltime/issues/508)) ([e397850](https://github.com/chrisjenx/pooltime/commit/e397850e2b31c797f2f6d659c1c2749d3112c473))
* **fleet:** the machines screen and the app say what takes a disk's space ([#515](https://github.com/chrisjenx/pooltime/issues/515)) ([98f9a52](https://github.com/chrisjenx/pooltime/commit/98f9a52b0177e082afc560627a72d596752bb3cf))
* **fleet:** what a view needs before it shows Allow and Deny ([#501](https://github.com/chrisjenx/pooltime/issues/501)) ([02545b0](https://github.com/chrisjenx/pooltime/commit/02545b057bcaa362faccc7003e6bff9efe59259d))


### Bug Fixes

* **fleet:** a session's news always reaches the phone, also when you were at a view ([#521](https://github.com/chrisjenx/pooltime/issues/521)) ([1b5f986](https://github.com/chrisjenx/pooltime/commit/1b5f9865d0aabbb0aff5513c5123998b16c01c9c))

## [1.77.0](https://github.com/chrisjenx/pooltime/compare/v1.76.0...v1.77.0) (2026-12-28)


### Features

* **app:** answer an assistant's questions one by one ([#464](https://github.com/chrisjenx/pooltime/issues/464)) ([afe2d22](https://github.com/chrisjenx/pooltime/commit/afe2d225621e6027872738e248aa09c0786fd498))
* **fleet:** a question an assistant has on its list doesn't show a second time ([#473](https://github.com/chrisjenx/pooltime/issues/473)) ([21f47ea](https://github.com/chrisjenx/pooltime/commit/21f47ea8bbe9ef2c1de5f6fe85ea4c0836a2c66c))
* **fleet:** a running session's model and effort can be changed ([#475](https://github.com/chrisjenx/pooltime/issues/475)) ([6987891](https://github.com/chrisjenx/pooltime/commit/6987891a193b482c3974183aa2b62230f2451c9b))
* **fleet:** old builds and caches go until half of the disk is free ([#485](https://github.com/chrisjenx/pooltime/issues/485)) ([d4e730c](https://github.com/chrisjenx/pooltime/commit/d4e730cb47ddb5cb6df691d5d24bdb4edb82c92b))
* **fleet:** the agent and server can pass on an Allow or Deny for a permission prompt (off by default, no view has the buttons yet) ([b68b1b3](https://github.com/chrisjenx/pooltime/commit/b68b1b348ce111ca8482430147069b61b50c48ed))
* **fleet:** the old Assistant and its ctrl+n screen are gone ([#483](https://github.com/chrisjenx/pooltime/issues/483)) ([58d5952](https://github.com/chrisjenx/pooltime/commit/58d595224e0f55343b3c94e549f5872e78995c80))


### Bug Fixes

* **deps:** security updates for serde_json, url, age and Guava ([#498](https://github.com/chrisjenx/pooltime/issues/498)) ([8974ea5](https://github.com/chrisjenx/pooltime/commit/8974ea5ed8e684a936d87b0b6454c3d976aca606))
* **fleet:** a process that is just ending no longer stops the cleanup of temporary folders ([#490](https://github.com/chrisjenx/pooltime/issues/490)) ([cc2ea8d](https://github.com/chrisjenx/pooltime/commit/cc2ea8de0464d752e6141930fb736269eae7b9b3))


### Performance

* **fleet:** the fleet's lists reach views compressed ([#484](https://github.com/chrisjenx/pooltime/issues/484)) ([3597e95](https://github.com/chrisjenx/pooltime/commit/3597e9594046c240f0707eb5a7fdef523dfbed8b))

## [1.76.0](https://github.com/chrisjenx/pooltime/compare/v1.75.0...v1.76.0) (2026-12-28)


### Features

* **fleet:** a session can publish a board of questions ([#457](https://github.com/chrisjenx/pooltime/issues/457)) ([e5e7a1f](https://github.com/chrisjenx/pooltime/commit/e5e7a1f043ca53847c977cbaffd96dcfb2f5378e))
* **fleet:** entering a worktree of the same project needs no yes (setting) ([#472](https://github.com/chrisjenx/pooltime/issues/472)) ([c020cb4](https://github.com/chrisjenx/pooltime/commit/c020cb46767322c87b714e71e8f4bbf49f5916b5))


### Bug Fixes

* **app:** a message stays until its session has it, and says why when it can't ([#458](https://github.com/chrisjenx/pooltime/issues/458)) ([9fc1633](https://github.com/chrisjenx/pooltime/commit/9fc16335f05d2e489c1b28052b55657814aa78c6))
* **fleet:** a reply reaches the session's open question, and is never delivered twice ([#459](https://github.com/chrisjenx/pooltime/issues/459)) ([360643e](https://github.com/chrisjenx/pooltime/commit/360643ecf60be12702e5888c1986ed3c448028f5))
* **view:** only the newest fleet list is kept while a session is open ([#479](https://github.com/chrisjenx/pooltime/issues/479)) ([e0749d9](https://github.com/chrisjenx/pooltime/commit/e0749d945b76d0bd45dafb4e5820a11b06102288))

## [1.75.0](https://github.com/chrisjenx/pooltime/compare/v1.74.0...v1.75.0) (2026-12-28)


### Features

* **fleet:** fleet_start takes an effort ([#470](https://github.com/chrisjenx/pooltime/issues/470)) ([3c8e07a](https://github.com/chrisjenx/pooltime/commit/3c8e07a95bd9307d8896f87fda0387ae01be8d8e))


### Bug Fixes

* **fleet:** fleet_start no longer stops at eight running sessions ([#471](https://github.com/chrisjenx/pooltime/issues/471)) ([b42948d](https://github.com/chrisjenx/pooltime/commit/b42948d353c79fb0c42ad1c97d2e37774a9f102c))
* **fleet:** shells left waiting for a file that can't come are stopped ([#469](https://github.com/chrisjenx/pooltime/issues/469)) ([b409367](https://github.com/chrisjenx/pooltime/commit/b409367bbc9c71611ac651bf0ff605da85aa5021))
* **view:** a machine with pinned sessions going offline no longer crashes the view ([#455](https://github.com/chrisjenx/pooltime/issues/455)) ([21284be](https://github.com/chrisjenx/pooltime/commit/21284be336ab7ddb5b8b0cff5ff097e407002e98))
* **view:** closing the terminal in the middle of a read no longer hangs the view ([#467](https://github.com/chrisjenx/pooltime/issues/467)) ([a56828f](https://github.com/chrisjenx/pooltime/commit/a56828f9ee08f26bf9b55a5ccb2bfe2bf84d456f))

## [1.74.0](https://github.com/chrisjenx/pooltime/compare/v1.73.0...v1.74.0) (2026-12-27)


### Features

* **assistant:** ticket ids open at the tracker you set, and a rule a session asks for waits for your yes ([#448](https://github.com/chrisjenx/pooltime/issues/448)) ([3d6691a](https://github.com/chrisjenx/pooltime/commit/3d6691ad96e4b0f882f9c537381447efa8611468))
* **fleet:** answer another session's question ([#445](https://github.com/chrisjenx/pooltime/issues/445)) ([923aa7b](https://github.com/chrisjenx/pooltime/commit/923aa7bfc0cb5e952cef1244f116dcc2edd0c4f6))

## [1.73.0](https://github.com/chrisjenx/pooltime/compare/v1.72.0...v1.73.0) (2026-12-27)


### Features

* **view:** a link to a session opens it ([#437](https://github.com/chrisjenx/pooltime/issues/437)) ([dcf6982](https://github.com/chrisjenx/pooltime/commit/dcf698242a09b535186c3e580fcbb2f415f15738))


### Bug Fixes

* **accounts:** login signs in to the fleet server's pool when that is the one in use ([#439](https://github.com/chrisjenx/pooltime/issues/439)) ([d8da062](https://github.com/chrisjenx/pooltime/commit/d8da062976b6798560a2ba27d9888e7d5f494d2e))
* **assistant:** questions close and stay when they should, and an answer reaches only the question it was for ([#438](https://github.com/chrisjenx/pooltime/issues/438)) ([589fbe7](https://github.com/chrisjenx/pooltime/commit/589fbe7216867d05dcfdeef081a2445f90466bab))
* **connect:** a profile moved off a remote pool always loses its record ([#447](https://github.com/chrisjenx/pooltime/issues/447)) ([6942624](https://github.com/chrisjenx/pooltime/commit/69426244dac34ff9f909c51f89902bcffd96d205))
* flaky and slow tests, a lost page for refused tunnels, and moves that gave up on a cut connection ([#440](https://github.com/chrisjenx/pooltime/issues/440)) ([aa908a5](https://github.com/chrisjenx/pooltime/commit/aa908a53921f6b85a5e49bfc147a1085d593e85c))

## [1.72.0](https://github.com/chrisjenx/pooltime/compare/v1.71.0...v1.72.0) (2026-12-26)


### Features

* **assistant:** decisions look and work like Claude Code's question dialog, with what to look at and do ([#431](https://github.com/chrisjenx/pooltime/issues/431)) ([e67ad8e](https://github.com/chrisjenx/pooltime/commit/e67ad8e416dc7800d22f684876a72562edc2c551))

## [1.71.0](https://github.com/chrisjenx/pooltime/compare/v1.70.0...v1.71.0) (2026-12-26)


### Features

* **fleet:** a failed update says what happened and what to do, with one phone alert ([#432](https://github.com/chrisjenx/pooltime/issues/432)) ([a33b559](https://github.com/chrisjenx/pooltime/commit/a33b55999f7c81ae455fba7a915ecbe8811f6d0c))
* **fleet:** each question of an open dialog can have its own answer ([#408](https://github.com/chrisjenx/pooltime/issues/408)) ([accf8ec](https://github.com/chrisjenx/pooltime/commit/accf8ec534890d3fbc91c86606bc14dfef1d685a))

## [1.70.0](https://github.com/chrisjenx/pooltime/compare/v1.69.0...v1.70.0) (2026-12-25)


### Features

* **fleet:** a failed agent update goes back to the old version by itself ([#427](https://github.com/chrisjenx/pooltime/issues/427)) ([f2bd837](https://github.com/chrisjenx/pooltime/commit/f2bd837d1e3143db2a1807222c3dc1690892f8c6))
* **fleet:** updates go one machine at a time and stop at the first failure ([#425](https://github.com/chrisjenx/pooltime/issues/425)) ([7944b83](https://github.com/chrisjenx/pooltime/commit/7944b8323fcdc85acfd054e475cdb22cc41a7cdc))


### Bug Fixes

* **fleet:** a failed Homebrew upgrade puts pooltime back, and agents restart safely ([#424](https://github.com/chrisjenx/pooltime/issues/424)) ([6acd8fd](https://github.com/chrisjenx/pooltime/commit/6acd8fd7859b7016f98b3405a50dc540cbdc4b8d))
* **view:** the machine you are on is no longer called offline when its agent is away ([#420](https://github.com/chrisjenx/pooltime/issues/420)) ([437c536](https://github.com/chrisjenx/pooltime/commit/437c536195ff353dd429423f9aaeefb3b805b1fe))

## [1.69.0](https://github.com/chrisjenx/pooltime/compare/v1.68.0...v1.69.0) (2026-12-25)


### Features

* **fleet:** sessions that need you while they work are listed and pushed ([#405](https://github.com/chrisjenx/pooltime/issues/405)) ([378838c](https://github.com/chrisjenx/pooltime/commit/378838cec0d24aba3868ce66c801c9a0a644487c))

## [1.68.0](https://github.com/chrisjenx/pooltime/compare/v1.67.0...v1.68.0) (2026-12-25)


### Features

* **assistant:** two keys send an answer, and every session of a project is on its page ([#404](https://github.com/chrisjenx/pooltime/issues/404)) ([4cf44f4](https://github.com/chrisjenx/pooltime/commit/4cf44f42af13b6194186231cf3f7786e4b705a9b))


### Bug Fixes

* **assistant:** questions are found, kept, and answered where they were asked ([#401](https://github.com/chrisjenx/pooltime/issues/401)) ([2a17056](https://github.com/chrisjenx/pooltime/commit/2a1705623b1239079d4c983366751b919aa767ea))

## [1.67.0](https://github.com/chrisjenx/pooltime/compare/v1.66.0...v1.67.0) (2026-12-24)


### Features

* **fleet:** sleeping sessions show in ListAgents on every machine, and a message wakes them ([#394](https://github.com/chrisjenx/pooltime/issues/394)) ([79de384](https://github.com/chrisjenx/pooltime/commit/79de3843b3205fe42dea794a7ffd0478f8070afd))

## [1.66.0](https://github.com/chrisjenx/pooltime/compare/v1.65.0...v1.66.0) (2026-12-24)


### Features

* **fleet:** pinned sessions keep one order across machines, the same in every view ([#391](https://github.com/chrisjenx/pooltime/issues/391)) ([936784b](https://github.com/chrisjenx/pooltime/commit/936784bf2b6a76d9db41e8bea8f33d002e6ca1a3))
* **view:** a plain click opens a link in a remote session, in your own browser ([#392](https://github.com/chrisjenx/pooltime/issues/392)) ([e3b8eb4](https://github.com/chrisjenx/pooltime/commit/e3b8eb4a3d3168540e2859593eab0788477b86c8))


### Bug Fixes

* **view:** an image pasted into a remote session arrives from any network, and a failed paste says why ([#390](https://github.com/chrisjenx/pooltime/issues/390)) ([aa9be06](https://github.com/chrisjenx/pooltime/commit/aa9be06e1314d872d6863493ebdd9f27c55c7d49))

## [1.65.0](https://github.com/chrisjenx/pooltime/compare/v1.64.0...v1.65.0) (2026-12-24)


### Features

* **fleet:** simulators belong to sessions, and sessions are told to share them ([#387](https://github.com/chrisjenx/pooltime/issues/387)) ([87278c3](https://github.com/chrisjenx/pooltime/commit/87278c3e9f484b93e857aae02fc6a73b0e65d657))

## [1.64.0](https://github.com/chrisjenx/pooltime/compare/v1.63.0...v1.64.0) (2026-12-24)


### Features

* **view:** the assistant suggests asking a session for a missing picture, reason or proof of testing first ([#385](https://github.com/chrisjenx/pooltime/issues/385)) ([7484749](https://github.com/chrisjenx/pooltime/commit/74847499cbb9b364058a94d09fd7b937f1dce51c)), refs [#375](https://github.com/chrisjenx/pooltime/issues/375)

## [1.63.0](https://github.com/chrisjenx/pooltime/compare/v1.62.0...v1.63.0) (2026-12-24)


### Features

* **fleet:** the agent stops what sessions left running and points out commands that never end ([#383](https://github.com/chrisjenx/pooltime/issues/383)) ([5929947](https://github.com/chrisjenx/pooltime/commit/5929947d535c526f3ea3b90a2fd2647ab974ccb0))
* **view:** the machines screen shows what uses each machine ([#381](https://github.com/chrisjenx/pooltime/issues/381)) ([616d1cb](https://github.com/chrisjenx/pooltime/commit/616d1cb89ce8975c12f571343ac0b906539639b4))

## [1.62.0](https://github.com/chrisjenx/pooltime/compare/v1.61.0...v1.62.0) (2026-12-23)


### Features

* **assistant:** it answers only on your rules or your own words, and can ask a session for what is missing ([#361](https://github.com/chrisjenx/pooltime/issues/361)) ([9aa09cf](https://github.com/chrisjenx/pooltime/commit/9aa09cfbccba2938342684948231fa2e69e6df06))

## [1.61.0](https://github.com/chrisjenx/pooltime/compare/v1.60.0...v1.61.0) (2026-12-23)


### Features

* **view:** each decision reads line by line, and the assistant says what an answer does before it goes ([#366](https://github.com/chrisjenx/pooltime/issues/366)) ([4fa2acc](https://github.com/chrisjenx/pooltime/commit/4fa2acc59fd47f499576b320ca6abd8c249494ff))


### Bug Fixes

* **statusline:** bars and other non-ASCII text are no longer cut into broken characters ([#373](https://github.com/chrisjenx/pooltime/issues/373)) ([a2a4cc2](https://github.com/chrisjenx/pooltime/commit/a2a4cc2890152eebbef5c0bdef1cef50eaee4b21))

## [1.60.0](https://github.com/chrisjenx/pooltime/compare/v1.59.0...v1.60.0) (2026-12-22)


### Features

* **fleet:** automated sessions run only on remote machines ([#340](https://github.com/chrisjenx/pooltime/issues/340)) ([0de7bb5](https://github.com/chrisjenx/pooltime/commit/0de7bb5ad5888d4dfd7d9f3d0ca5c6f2d9d1a77e))
* **fleet:** cleanup deletes old leftovers in $TMPDIR and /tmp on every machine ([#368](https://github.com/chrisjenx/pooltime/issues/368)) ([0b8a304](https://github.com/chrisjenx/pooltime/commit/0b8a30421d4b7da3b0057d95e300fd7fde728620))


### Bug Fixes

* **view:** a link finds a file named long ago, and every file opens in the browser ([#371](https://github.com/chrisjenx/pooltime/issues/371)) ([d024cb4](https://github.com/chrisjenx/pooltime/commit/d024cb472113bf6c988d89a54931571c3c5eb5aa))

## [1.59.0](https://github.com/chrisjenx/pooltime/compare/v1.58.1...v1.59.0) (2026-12-22)


### Features

* **fleet:** cleanup reports old leftovers in $TMPDIR and /tmp on remote machines ([#351](https://github.com/chrisjenx/pooltime/issues/351)) ([8d355ce](https://github.com/chrisjenx/pooltime/commit/8d355ce867fa07ddee098935869bc82edb95443b))


### Bug Fixes

* **assistant:** the judge reads only its session, project and memory, whatever the profile allows ([#355](https://github.com/chrisjenx/pooltime/issues/355)) ([03a30d8](https://github.com/chrisjenx/pooltime/commit/03a30d8206d5e9be4ec80148a62413b73a414924))
* **fleet:** a move finds secrets in more places and refuses less ordinary work ([#363](https://github.com/chrisjenx/pooltime/issues/363)) ([db9361f](https://github.com/chrisjenx/pooltime/commit/db9361f54dda2ed31ee86de32a9e9c334ff187b6))
* **fleet:** ssh connections outlast a fleet server restart, and agent updates wait for them ([#353](https://github.com/chrisjenx/pooltime/issues/353)) ([7c5682e](https://github.com/chrisjenx/pooltime/commit/7c5682e4df388cc12731aebdc0ec35639be1a00d))
* **secrets:** add compares values exactly and keeps Bitwarden's message ([#354](https://github.com/chrisjenx/pooltime/issues/354)) ([dac6fd2](https://github.com/chrisjenx/pooltime/commit/dac6fd257ef45367acf8d2f77fe3b8b80da48f67))

## [1.58.1](https://github.com/chrisjenx/pooltime/compare/v1.58.0...v1.58.1) (2026-12-22)


### Bug Fixes

* **fleet:** a session that was cleared, resumed or compacted moves with the conversation it runs now ([#346](https://github.com/chrisjenx/pooltime/issues/346)) ([e815bba](https://github.com/chrisjenx/pooltime/commit/e815bba39e9a822b2e16ca275052f6352694e1fb)), refs [#342](https://github.com/chrisjenx/pooltime/issues/342)

## [1.58.0](https://github.com/chrisjenx/pooltime/compare/v1.57.0...v1.58.0) (2026-12-22)


### Features

* **fleet:** new sessions start on a remote machine unless you say otherwise ([#341](https://github.com/chrisjenx/pooltime/issues/341)) ([57f8037](https://github.com/chrisjenx/pooltime/commit/57f803719d13f7b35e2071d26e66886567886c77))


### Bug Fixes

* **fleet:** a new MCP server in a repo no longer holds a started session ([#339](https://github.com/chrisjenx/pooltime/issues/339)) ([db8ca2c](https://github.com/chrisjenx/pooltime/commit/db8ca2c06a45665690073d32fabbb71119be3f2f))
* **view:** a file path broken over lines is one link to the whole file ([#318](https://github.com/chrisjenx/pooltime/issues/318)) ([7eb7d39](https://github.com/chrisjenx/pooltime/commit/7eb7d39b0c60974fbe6fe8b474b2339fddc07008))

## [1.57.0](https://github.com/chrisjenx/pooltime/compare/v1.56.0...v1.57.0) (2026-12-22)


### Features

* **assistant:** one sentence on where each project stands, and one on what is moving ([#334](https://github.com/chrisjenx/pooltime/issues/334)) ([6871a0a](https://github.com/chrisjenx/pooltime/commit/6871a0aad7bdbb2b1b41aedb425b6d7acc06d10c))
* **secrets:** updates keep the guard rules current by themselves ([#333](https://github.com/chrisjenx/pooltime/issues/333)) ([13c421c](https://github.com/chrisjenx/pooltime/commit/13c421c9c093fe4d4f119b785a6071b8921658ff))


### Bug Fixes

* **fleet:** a move checks staged files, edits and the conversation for secrets ([#309](https://github.com/chrisjenx/pooltime/issues/309)) ([ea28423](https://github.com/chrisjenx/pooltime/commit/ea28423975337908113381105407949c7ecadea9))

## [1.56.0](https://github.com/chrisjenx/pooltime/compare/v1.55.0...v1.56.0) (2026-12-22)


### Features

* **fleet:** automated sessions list in one folded group and are removed when done ([#315](https://github.com/chrisjenx/pooltime/issues/315)) ([1b7e4d9](https://github.com/chrisjenx/pooltime/commit/1b7e4d904ba2c069e9624c3402148a5ce756add1))

## [1.55.0](https://github.com/chrisjenx/pooltime/compare/v1.54.0...v1.55.0) (2026-12-22)


### Features

* **assistant:** best guesses marked as guesses, a topic per decision, and an answer per question ([#321](https://github.com/chrisjenx/pooltime/issues/321)) ([1d14df5](https://github.com/chrisjenx/pooltime/commit/1d14df5aedc4c2acc648135fbe0d0bfc22652f63))


### Bug Fixes

* **fleet:** an agent update lets the answers it relays finish ([#329](https://github.com/chrisjenx/pooltime/issues/329)) ([eb983cb](https://github.com/chrisjenx/pooltime/commit/eb983cb64173f2f365b09be184dddc2ba768887d))
* **secrets:** secrets add stores values up to 7,439 bytes instead of failing over 3,695 ([#314](https://github.com/chrisjenx/pooltime/issues/314)) ([d157c87](https://github.com/chrisjenx/pooltime/commit/d157c87f58875065c0c0c303c520134620991b14))

## [1.54.0](https://github.com/chrisjenx/pooltime/compare/v1.53.0...v1.54.0) (2026-12-22)


### Features

* **fleet:** sessions know a new session means one in the fleet, a subagent one inside theirs ([#316](https://github.com/chrisjenx/pooltime/issues/316)) ([6f086d6](https://github.com/chrisjenx/pooltime/commit/6f086d646aeaf3a39fd672bbfbcdfa7642b98bc4))


### Bug Fixes

* **fleet:** a moved session is no longer listed on the machine it left ([#319](https://github.com/chrisjenx/pooltime/issues/319)) ([2312e7f](https://github.com/chrisjenx/pooltime/commit/2312e7f827a7ce68caee7b98bcd3ddcfa1cc2177))

## [1.53.0](https://github.com/chrisjenx/pooltime/compare/v1.52.0...v1.53.0) (2026-12-22)


### Features

* **view:** the Assistant opens on projects, and a project page settles its decisions ([#312](https://github.com/chrisjenx/pooltime/issues/312)) ([66f0f46](https://github.com/chrisjenx/pooltime/commit/66f0f461f8410f89eec46ba6e9c09f05f96f635e))

## [1.52.0](https://github.com/chrisjenx/pooltime/compare/v1.51.0...v1.52.0) (2026-12-22)


### Features

* **fleet:** a new session can go to a machine that doesn't have the repo yet ([#308](https://github.com/chrisjenx/pooltime/issues/308)) ([2c70a98](https://github.com/chrisjenx/pooltime/commit/2c70a9872a6b6f2ebefe612a4c813b7a98dfbfb2))

## [1.51.0](https://github.com/chrisjenx/pooltime/compare/v1.50.0...v1.51.0) (2026-12-21)


### Features

* **fleet:** idle sessions move to a newly installed Claude Code by themselves ([#300](https://github.com/chrisjenx/pooltime/issues/300)) ([1c0754f](https://github.com/chrisjenx/pooltime/commit/1c0754f3ca7e94dc0e3d0d8a404017edbc79fae2))

## [1.50.0](https://github.com/chrisjenx/pooltime/compare/v1.49.0...v1.50.0) (2026-12-21)


### Features

* **fleet:** sessions know how to show you a file ([#302](https://github.com/chrisjenx/pooltime/issues/302)) ([0944c51](https://github.com/chrisjenx/pooltime/commit/0944c517d1ef40d6be2cdc2ad4c3b077554dce31))


### Bug Fixes

* **secrets:** secrets add --env refuses a value of several lines instead of storing its first ([#301](https://github.com/chrisjenx/pooltime/issues/301)) ([1889beb](https://github.com/chrisjenx/pooltime/commit/1889bebffa613def366d21e4bc0df042fe321c65))

## [1.49.0](https://github.com/chrisjenx/pooltime/compare/v1.48.1...v1.49.0) (2026-12-21)


### Features

* **fleet:** a move carries the worktree and the conversation, nothing else ([#295](https://github.com/chrisjenx/pooltime/issues/295)) ([0d4f29f](https://github.com/chrisjenx/pooltime/commit/0d4f29fb71171842d1c2ded1080080bd0117c170))
* **fleet:** sessions keep every file in their worktree, and the audit asks before it moves any ([#291](https://github.com/chrisjenx/pooltime/issues/291)) ([7cf1d1b](https://github.com/chrisjenx/pooltime/commit/7cf1d1b02cbdf144f9adaefda31b5c350a0590dc))


### Bug Fixes

* **statusline:** the pool's address comes from the profile's own settings, never a stale copy ([#297](https://github.com/chrisjenx/pooltime/issues/297)) ([893cc6e](https://github.com/chrisjenx/pooltime/commit/893cc6eaa57a1b71539601279716e77ef83e7d34))

## [1.48.1](https://github.com/chrisjenx/pooltime/compare/v1.48.0...v1.48.1) (2026-12-21)


### Bug Fixes

* stop pinning Sonnet and Haiku, so new Claude models reach every profile ([#292](https://github.com/chrisjenx/pooltime/issues/292)) ([94695bc](https://github.com/chrisjenx/pooltime/commit/94695bc99e8006b61de3e6684516c26e05ab03b9))

## [1.48.0](https://github.com/chrisjenx/pooltime/compare/v1.47.0...v1.48.0) (2026-12-21)


### Features

* **fleet:** moves use only the v2 paths, and an older machine is refused ([#286](https://github.com/chrisjenx/pooltime/issues/286)) ([6282e6f](https://github.com/chrisjenx/pooltime/commit/6282e6fa7ba6602d31add04df947d8844ec63c1f))

## [1.47.0](https://github.com/chrisjenx/pooltime/compare/v1.46.0...v1.47.0) (2026-12-21)


### Features

* **view:** the Assistant card leads with a brief and what I'd say (tab agrees) ([#283](https://github.com/chrisjenx/pooltime/issues/283)) ([d4f6ec2](https://github.com/chrisjenx/pooltime/commit/d4f6ec2c53bdcb8356f70b28e5b35b4fcbd10c31))


### Bug Fixes

* main's tests build again (a move test's SshHost gets its location) ([#282](https://github.com/chrisjenx/pooltime/issues/282)) ([4a9e697](https://github.com/chrisjenx/pooltime/commit/4a9e6978af371e8c8016afbecd06424f4b0b2de5))

## [1.46.0](https://github.com/chrisjenx/pooltime/compare/v1.45.0...v1.46.0) (2026-12-21)


### Features

* **secrets:** a session asks, then adds a key on the owner's laptop through the tunnel ([#275](https://github.com/chrisjenx/pooltime/issues/275)) ([b391d5c](https://github.com/chrisjenx/pooltime/commit/b391d5ccaf1e1cd31f478a5a8d994034f3f024d5))

## [1.45.0](https://github.com/chrisjenx/pooltime/compare/v1.44.1...v1.45.0) (2026-12-21)


### Features

* **fleet:** a move's commits go over pooltime ssh, then the pack, then the git remote ([#279](https://github.com/chrisjenx/pooltime/issues/279)) ([291340a](https://github.com/chrisjenx/pooltime/commit/291340a497ca1adf1457fbdddae2b349187ed000))


### Bug Fixes

* **view:** remote images, audio and video load, and media opens in the Mac's own apps ([#273](https://github.com/chrisjenx/pooltime/issues/273)) ([8b7238c](https://github.com/chrisjenx/pooltime/commit/8b7238c13b058e49f39dd5359e7365063ad1af6d))

## [1.44.1](https://github.com/chrisjenx/pooltime/compare/v1.44.0...v1.44.1) (2026-12-21)


### Bug Fixes

* **view:** a dropped connection reattaches the session instead of leaving it ([#274](https://github.com/chrisjenx/pooltime/issues/274)) ([6676e44](https://github.com/chrisjenx/pooltime/commit/6676e4446f06a2e26607092d1d03e9f522615ca1))

## [1.44.0](https://github.com/chrisjenx/pooltime/compare/v1.43.0...v1.44.0) (2026-12-21)


### Features

* **fleet:** sessions keep scratch files in their checkout's .scratch/, and the audit moves strays there ([#272](https://github.com/chrisjenx/pooltime/issues/272)) ([b372053](https://github.com/chrisjenx/pooltime/commit/b3720535ab16e506b3c00bfd603364fd2add889b))


### Bug Fixes

* **fleet:** a stopping pool takes no new relayed inference, and a restarting agent keeps its profiles on the relay ([#267](https://github.com/chrisjenx/pooltime/issues/267)) ([24f8565](https://github.com/chrisjenx/pooltime/commit/24f8565d482e80c6a619203cebac506d6a8ddea4))

## [1.43.0](https://github.com/chrisjenx/pooltime/compare/v1.42.0...v1.43.0) (2026-12-21)


### Features

* **fleet:** a move takes the session's whole work tree, less build output, and asks it to clean first ([#262](https://github.com/chrisjenx/pooltime/issues/262)) ([db4640a](https://github.com/chrisjenx/pooltime/commit/db4640a82c25c8dcc21c2f087cc1ff84212d5893))
* **secrets:** pooltime secrets add Deploy NAME asks for the value and unlocks Bitwarden itself ([#257](https://github.com/chrisjenx/pooltime/issues/257)) ([22ab356](https://github.com/chrisjenx/pooltime/commit/22ab35606fc41fd7c83d35453214c581a2e1666d))

## [1.42.0](https://github.com/chrisjenx/pooltime/compare/v1.41.1...v1.42.0) (2026-12-21)


### Features

* **fleet:** inference to the pool goes over the fleet server's TLS, plain text only on loopback ([#261](https://github.com/chrisjenx/pooltime/issues/261)) ([b57e0bf](https://github.com/chrisjenx/pooltime/commit/b57e0bfa2329fa253de71770a849aceec35cc8ce))
* **plugin:** /pooltime:audit cleans up a project's Claude setup for the fleet ([#252](https://github.com/chrisjenx/pooltime/issues/252)) ([88fd144](https://github.com/chrisjenx/pooltime/commit/88fd144871d933c95028b0bff4f7a900b59c443c))


### Bug Fixes

* **fleet:** the fleet rule says ssh reaches every machine, the laptop too, through the fleet server ([#264](https://github.com/chrisjenx/pooltime/issues/264)) ([ead80c2](https://github.com/chrisjenx/pooltime/commit/ead80c23f30ed49b27483e9ca3bc90623c75b735))

## [1.41.1](https://github.com/chrisjenx/pooltime/compare/v1.41.0...v1.41.1) (2026-12-21)


### Bug Fixes

* **fleet:** MCP policy URL patterns match the way Claude Code documents them ([#260](https://github.com/chrisjenx/pooltime/issues/260)) ([7b85e9a](https://github.com/chrisjenx/pooltime/commit/7b85e9a084297339ab19e589b8b964c4ba0f0cec))
* **view:** a remote session's HTML pages run their scripts, each session in its own origin ([#256](https://github.com/chrisjenx/pooltime/issues/256)) ([16f893e](https://github.com/chrisjenx/pooltime/commit/16f893e2fc0201749c71035a2152d4ca0c2509c1))
* **view:** Shift+Enter adds a line in sessions opened from pooltime view ([#259](https://github.com/chrisjenx/pooltime/issues/259)) ([528c808](https://github.com/chrisjenx/pooltime/commit/528c8088fbb45f266c1368b61b5036ca3fa21fb3))

## [1.41.0](https://github.com/chrisjenx/pooltime/compare/v1.40.0...v1.41.0) (2026-12-21)


### Features

* **fleet:** a shorter fleet rule that covers sessions and lasting work, and shorter guard rules ([#250](https://github.com/chrisjenx/pooltime/issues/250)) ([eba9239](https://github.com/chrisjenx/pooltime/commit/eba92391b90de71dc553c2de2426f456cd483d0d))
* **fleet:** the broker signs in like Claude Code's plugins, with their client id and a localhost callback ([#248](https://github.com/chrisjenx/pooltime/issues/248)) ([1e8b347](https://github.com/chrisjenx/pooltime/commit/1e8b3472d785e2450c35d0a58b2e6ad4f38df61e))
* **view:** Assistant cards say what is open and what you can do ([#254](https://github.com/chrisjenx/pooltime/issues/254)) ([883abff](https://github.com/chrisjenx/pooltime/commit/883abff029c9568a17f8d286842671a4594a6cf7))

## [1.40.0](https://github.com/chrisjenx/pooltime/compare/v1.39.0...v1.40.0) (2026-12-21)


### Features

* **fleet:** a move verifies the copy before switching, says what failed, and cleans up within bounds ([#243](https://github.com/chrisjenx/pooltime/issues/243)) ([0e8fe79](https://github.com/chrisjenx/pooltime/commit/0e8fe799392a5b507ab984d42f486f4080c2b8f8))
* **fleet:** a moved session's home folders on the old machine are renamed or marked once the new one has them ([#251](https://github.com/chrisjenx/pooltime/issues/251)) ([48db161](https://github.com/chrisjenx/pooltime/commit/48db161fc60d6b4f518f5d0d37bbdcde0870c496))
* **view:** ctrl+n opens the Assistant and goes back where you were ([#245](https://github.com/chrisjenx/pooltime/issues/245)) ([ed92313](https://github.com/chrisjenx/pooltime/commit/ed9231333332c8e1a4a360c5f83cf634b0bb96ff))


### Bug Fixes

* **fleet:** a moved session never merges into a main checkout ahead of it; it gets its own worktree ([#249](https://github.com/chrisjenx/pooltime/issues/249)) ([fe8aaf9](https://github.com/chrisjenx/pooltime/commit/fe8aaf922986c898220bc5ef0fc7b2f7100b2d40))
* **view:** a level or care change shows at once in the Assistant list and card ([#247](https://github.com/chrisjenx/pooltime/issues/247)) ([b3803b6](https://github.com/chrisjenx/pooltime/commit/b3803b6b9d3719da3aace44230a8bcb2daff105c))

## [1.39.0](https://github.com/chrisjenx/pooltime/compare/v1.38.0...v1.39.0) (2026-12-20)


### Features

* **fleet:** a move checks the target before stopping the session (--check for a dry run) ([#239](https://github.com/chrisjenx/pooltime/issues/239)) ([e95bfa6](https://github.com/chrisjenx/pooltime/commit/e95bfa62da19d91af5f7c38e062cd16647709924))
* **plugin:** /pooltime:move-remote and /pooltime:move-local, and a machine picker for /pooltime:move ([#238](https://github.com/chrisjenx/pooltime/issues/238)) ([c8eb49e](https://github.com/chrisjenx/pooltime/commit/c8eb49e234d62864863183518cca48bf722bdf05))


### Bug Fixes

* **fleet:** a session on a detached HEAD with uncommitted work moves, and a failed move tells the session why ([#233](https://github.com/chrisjenx/pooltime/issues/233)) ([8e0c2cf](https://github.com/chrisjenx/pooltime/commit/8e0c2cf193a6a24f929e93014855bfb54bc17556))

## [1.38.0](https://github.com/chrisjenx/pooltime/compare/v1.37.1...v1.38.0) (2026-12-20)


### Features

* **fleet:** a shared rule tells every session how fleet machines work ([#235](https://github.com/chrisjenx/pooltime/issues/235)) ([59e1884](https://github.com/chrisjenx/pooltime/commit/59e1884cbd8559956bccb1149b11a9d13cd75c87))


### Bug Fixes

* **fleet:** a move doesn't read through a home folder it leaves out for size ([#237](https://github.com/chrisjenx/pooltime/issues/237)) ([ccdffb1](https://github.com/chrisjenx/pooltime/commit/ccdffb171c626a531b0d2c53d8ccc1b5e5a12e54))

## [1.37.1](https://github.com/chrisjenx/pooltime/compare/v1.37.0...v1.37.1) (2026-12-20)


### Bug Fixes

* **view:** the assistant card shows what the session said and asked ([#236](https://github.com/chrisjenx/pooltime/issues/236)) ([4b16bc7](https://github.com/chrisjenx/pooltime/commit/4b16bc7c0efff2b8bb5c8753910596c79f830470))

## [1.37.0](https://github.com/chrisjenx/pooltime/compare/v1.36.0...v1.37.0) (2026-12-20)


### Features

* **fleet:** files and apps go over pooltime ssh; fleet_fetch and fleet_show_app are removed ([#228](https://github.com/chrisjenx/pooltime/issues/228)) ([19f5b08](https://github.com/chrisjenx/pooltime/commit/19f5b08b9bdc4008a5ce4881a4eb8398275e0f00))
* **fleet:** moves copy files with rsync over fleet ssh ([#231](https://github.com/chrisjenx/pooltime/issues/231)) ([4ecfb22](https://github.com/chrisjenx/pooltime/commit/4ecfb22711311b8ccbbab9714e3964410500b219))


### Bug Fixes

* **fleet:** a repo's worktrees, branches and folders share its assistant level ([#234](https://github.com/chrisjenx/pooltime/issues/234)) ([589c69d](https://github.com/chrisjenx/pooltime/commit/589c69d376cdae82be14dbb30fea6be8db2a12aa))
* **fleet:** adopt never edits Claude Code's Keychain item or waits on a dialog ([#232](https://github.com/chrisjenx/pooltime/issues/232)) ([aa30b25](https://github.com/chrisjenx/pooltime/commit/aa30b2526966dd72ac280efb991d2a5a20414bdb))
* **fleet:** ssh follow-ups ([#227](https://github.com/chrisjenx/pooltime/issues/227)) ([f59f766](https://github.com/chrisjenx/pooltime/commit/f59f7668f21513644ee15d7e442cf0275ecaf4da))
* **fleet:** ssh handshake timeout and recipe fixes ([#230](https://github.com/chrisjenx/pooltime/issues/230)) ([37ad840](https://github.com/chrisjenx/pooltime/commit/37ad8405071203f454a1497a09794029914e1366))

## [1.36.0](https://github.com/chrisjenx/pooltime/compare/v1.35.1...v1.36.0) (2026-12-20)


### Features

* **fleet:** a moved session takes what it uses outside its checkout ([#219](https://github.com/chrisjenx/pooltime/issues/219)) ([5989106](https://github.com/chrisjenx/pooltime/commit/59891063a12864c8459d5c53d2fbabea619445c1))
* **fleet:** ssh to any fleet machine through the fleet server ([#224](https://github.com/chrisjenx/pooltime/issues/224)) ([b911671](https://github.com/chrisjenx/pooltime/commit/b9116718541df08e60b08f8740e69c5b53176db9))

## [1.35.1](https://github.com/chrisjenx/pooltime/compare/v1.35.0...v1.35.1) (2026-12-20)


### Bug Fixes

* **fleet:** a move no longer times out when Claude Code calls the session blocked after its handover ([#225](https://github.com/chrisjenx/pooltime/issues/225)) ([0a86e7e](https://github.com/chrisjenx/pooltime/commit/0a86e7e6a2e0270703f586dbf542db06168ff5ac))
* **fleet:** MCP sign-ins move to the broker while Claude Code sessions keep running ([#214](https://github.com/chrisjenx/pooltime/issues/214)) ([b475c90](https://github.com/chrisjenx/pooltime/commit/b475c90bd79fc1fb25669da26d415a7eb9beacab))

## [1.35.0](https://github.com/chrisjenx/pooltime/compare/v1.34.0...v1.35.0) (2026-12-20)


### Features

* **fleet:** peer messages retry, always report failures and follow a moved session; stand-ins use the plain name when unique ([#222](https://github.com/chrisjenx/pooltime/issues/222)) ([f8745a7](https://github.com/chrisjenx/pooltime/commit/f8745a7ed73219f33d9a2831fb91d0f8fa0d1115))


### Bug Fixes

* **fleet:** a move's cleanup finishes and keeps messages working, and a session joins a main checkout ahead of it ([#218](https://github.com/chrisjenx/pooltime/issues/218)) ([56145fd](https://github.com/chrisjenx/pooltime/commit/56145fd239b08b7699f61b8db6d51facf0fe2d18))
* **view:** assistant TUI fidelity pass: space-to-write card, question-first rows, level picker, risk tags ([#220](https://github.com/chrisjenx/pooltime/issues/220)) ([b9ca486](https://github.com/chrisjenx/pooltime/commit/b9ca48622fa2ee862bcefcbb08f183e381f7c9e0))

## [1.34.0](https://github.com/chrisjenx/pooltime/compare/v1.33.0...v1.34.0) (2026-12-20)


### Features

* **app:** quiet push: hold phone pushes while you're at pooltime view ([#216](https://github.com/chrisjenx/pooltime/issues/216)) ([50bd901](https://github.com/chrisjenx/pooltime/commit/50bd901f4537af21d7d85eb28ec220fd1a58e8ff))

## [1.33.0](https://github.com/chrisjenx/pooltime/compare/v1.32.2...v1.33.0) (2026-12-20)


### Features

* **fleet:** a moved session keeps its worktree name, and a session on main stays on main ([#211](https://github.com/chrisjenx/pooltime/issues/211)) ([b132efc](https://github.com/chrisjenx/pooltime/commit/b132efc4543b0a8a1cce28844d4f9b8d1562c55b))
* **secrets:** guard rules for Claude sessions, plus follow-up fixes ([#212](https://github.com/chrisjenx/pooltime/issues/212)) ([57ef8c4](https://github.com/chrisjenx/pooltime/commit/57ef8c47111065a6aa69158ab6ae31e174966714))
* **view:** show a moving session's route and wait for it instead of opening it ([#210](https://github.com/chrisjenx/pooltime/issues/210)) ([197ece8](https://github.com/chrisjenx/pooltime/commit/197ece8f8b613eb8f45aa1926c0eff1b3e5fe8d2))

## [1.32.2](https://github.com/chrisjenx/pooltime/compare/v1.32.1...v1.32.2) (2026-12-20)


### Bug Fixes

* **fleet:** a session goes home even with another session running in that checkout ([#209](https://github.com/chrisjenx/pooltime/issues/209)) ([97f9b57](https://github.com/chrisjenx/pooltime/commit/97f9b570a74a6e9621a0e14ceb61c9f992e67b5c))

## [1.32.1](https://github.com/chrisjenx/pooltime/compare/v1.32.0...v1.32.1) (2026-12-20)


### Bug Fixes

* **fleet:** fleet update stops waiting when the server's self-update failed ([#207](https://github.com/chrisjenx/pooltime/issues/207)) ([938e4e4](https://github.com/chrisjenx/pooltime/commit/938e4e48cce052476e1557fee6eda242f1418f04))

## [1.32.0](https://github.com/chrisjenx/pooltime/compare/v1.31.0...v1.32.0) (2026-12-20)


### Features

* **fleet:** /pooltime:move plugin skill, and a move back home isn't blocked by the repo's worktrees ([#201](https://github.com/chrisjenx/pooltime/issues/201)) ([72e2fc4](https://github.com/chrisjenx/pooltime/commit/72e2fc41cf0b0ceb33ee0beb90e65e58834534bb))
* **fleet:** plugin skills for the other fleet tools: /pooltime:machines, start, fetch, show-app ([#204](https://github.com/chrisjenx/pooltime/issues/204)) ([3563c09](https://github.com/chrisjenx/pooltime/commit/3563c090acdda59c3a3a20a2fa277f2c3c88cebb))


### Bug Fixes

* **fleet:** fleet update shows which install step a machine is on instead of "updating…" ([#200](https://github.com/chrisjenx/pooltime/issues/200)) ([f0bdce7](https://github.com/chrisjenx/pooltime/commit/f0bdce7f1ccc07d01951ac02e2ed52eca08d2610))

## [1.31.0](https://github.com/chrisjenx/pooltime/compare/v1.30.0...v1.31.0) (2026-12-20)


### Features

* **secrets:** run deploys with keys from a Bitwarden collection ([#199](https://github.com/chrisjenx/pooltime/issues/199)) ([2bca410](https://github.com/chrisjenx/pooltime/commit/2bca4103e9e17ab522482a7caf2a4af100bf0089))

## [1.30.0](https://github.com/chrisjenx/pooltime/compare/v1.29.0...v1.30.0) (2026-12-19)


### Features

* **fleet:** sessions clean up after themselves (worktrees on merge, a folder per no-project session) ([#192](https://github.com/chrisjenx/pooltime/issues/192)) ([955a5cb](https://github.com/chrisjenx/pooltime/commit/955a5cb3e4403023385ded35294fd818bba3b474))


### Bug Fixes

* **fleet:** the fleet server restarts itself after its host self-updates ([#197](https://github.com/chrisjenx/pooltime/issues/197)) ([07fb3f7](https://github.com/chrisjenx/pooltime/commit/07fb3f779ad0ac94f27b17f91fc91278d9da5657))

## [1.29.0](https://github.com/chrisjenx/pooltime/compare/v1.28.0...v1.29.0) (2026-12-19)


### Features

* **fleet:** sessions install and launch an Android app on another machine's emulator with fleet_show_app ([#194](https://github.com/chrisjenx/pooltime/issues/194)) ([9a5c306](https://github.com/chrisjenx/pooltime/commit/9a5c306695ccfdbe23cbf95a7d55392ea46931aa))


### Bug Fixes

* **fleet:** count cached files as free memory, show memory pressure in the view ([#195](https://github.com/chrisjenx/pooltime/issues/195)) ([f95abea](https://github.com/chrisjenx/pooltime/commit/f95abeaacafadc572b06c9adca26b8c4a245198d))

## [1.28.0](https://github.com/chrisjenx/pooltime/compare/v1.27.0...v1.28.0) (2026-12-19)


### Features

* **fleet:** sessions copy files from another machine with fleet_fetch ([#188](https://github.com/chrisjenx/pooltime/issues/188)) ([5eb519e](https://github.com/chrisjenx/pooltime/commit/5eb519e0616e3428ced265b558de3eaeaf680708))
* releases are signed (Ed25519 + post-quantum ML-DSA-65) and pooltime installs only signed releases ([#183](https://github.com/chrisjenx/pooltime/issues/183)) ([c32c404](https://github.com/chrisjenx/pooltime/commit/c32c404e5485a52948e0127ecf9b3cc7fcfe54ff))


### Bug Fixes

* **app:** a laptop session's conversation and files open instead of loading forever ([#191](https://github.com/chrisjenx/pooltime/issues/191)) ([6635cee](https://github.com/chrisjenx/pooltime/commit/6635ceefeda0a957862687dc2c064fdf3e10a15f))
* **fleet:** session moves return home, keep file modes, and can start from inside a session ([#193](https://github.com/chrisjenx/pooltime/issues/193)) ([735b1be](https://github.com/chrisjenx/pooltime/commit/735b1be8bea75eb6578d4f196d97f428297770a2))

## [1.27.0](https://github.com/chrisjenx/pooltime/compare/v1.26.2...v1.27.0) (2026-12-19)


### Features

* **fleet:** command-line sign-ins on the laptop (gh, and any tool you name) reach every machine ([#186](https://github.com/chrisjenx/pooltime/issues/186)) ([5931f29](https://github.com/chrisjenx/pooltime/commit/5931f297adbb967ef9f6dd66fd8608dfc688fabb))
* **fleet:** sessions can stop and remove fleet sessions with fleet_stop and fleet_remove ([#180](https://github.com/chrisjenx/pooltime/issues/180)) ([72a6b5b](https://github.com/chrisjenx/pooltime/commit/72a6b5bd66345385a90e57a773608df245fb8e0c))
* **fleet:** sessions on a machine that went offline stay listed and reconnect when it's back ([#176](https://github.com/chrisjenx/pooltime/issues/176)) ([eeb55ce](https://github.com/chrisjenx/pooltime/commit/eeb55cecc24c0641cc3e643e785f9a989a3e5358))


### Bug Fixes

* **fleet:** a diff panel closed on one machine stays closed on the others ([#182](https://github.com/chrisjenx/pooltime/issues/182)) ([1dc5bb8](https://github.com/chrisjenx/pooltime/commit/1dc5bb8940ce7bd6d5e429d7394f12e65433ad22))
* **fleet:** fleet update says when the server is stuck behind the newest release ([#178](https://github.com/chrisjenx/pooltime/issues/178)) ([cf16a0b](https://github.com/chrisjenx/pooltime/commit/cf16a0b67b3d36f62680d1a170aa082f0a86b15e))
* **fleet:** the attach relay retries a failed dial-back, reaps its sessions before an agent restart, and fits several view windows ([#185](https://github.com/chrisjenx/pooltime/issues/185)) ([3c27165](https://github.com/chrisjenx/pooltime/commit/3c27165ff921b0c5f4d9dc85781199f69546e2f4))

## [1.26.2](https://github.com/chrisjenx/pooltime/compare/v1.26.1...v1.26.2) (2026-12-19)


### Bug Fixes

* **fleet:** `fleet update` sees a release that just landed ([#179](https://github.com/chrisjenx/pooltime/issues/179)) ([0ff17e0](https://github.com/chrisjenx/pooltime/commit/0ff17e0a535a05b7593723c6954aaec2eb5d9237))
* **fleet:** session moves keep what was running, survive flaky networks and never leave two copies ([#177](https://github.com/chrisjenx/pooltime/issues/177)) ([c0c8f4c](https://github.com/chrisjenx/pooltime/commit/c0c8f4c333ad4dfb005f900638e8021fa52b5282))

## [1.26.1](https://github.com/chrisjenx/pooltime/compare/v1.26.0...v1.26.1) (2026-12-19)


### Bug Fixes

* **app:** answers to a question are kept when you switch sessions ([#173](https://github.com/chrisjenx/pooltime/issues/173)) ([73dc706](https://github.com/chrisjenx/pooltime/commit/73dc7063796b505dda93fb8eb5f8b37551762716))
* **fleet:** a wait for input keeps the turn's origin for the finished push ([#174](https://github.com/chrisjenx/pooltime/issues/174)) ([60ad0cd](https://github.com/chrisjenx/pooltime/commit/60ad0cdfe67b2651f66f58e044a4e89aeae76d6e))

## [1.26.0](https://github.com/chrisjenx/pooltime/compare/v1.25.0...v1.26.0) (2026-12-19)


### Features

* **fleet:** move a session between machines ([#171](https://github.com/chrisjenx/pooltime/issues/171)) ([aece64c](https://github.com/chrisjenx/pooltime/commit/aece64cc670e436fb70a73014b1af604ded072bc))

## [1.25.0](https://github.com/chrisjenx/pooltime/compare/v1.24.0...v1.25.0) (2026-12-19)


### Features

* **fleet:** [@remote](https://github.com/remote) and [@local](https://github.com/local) machine targets ([#166](https://github.com/chrisjenx/pooltime/issues/166)) ([2aed95d](https://github.com/chrisjenx/pooltime/commit/2aed95d5900d017d478f78557d40866705d665b8))
* **fleet:** sessions talk across machines ([#170](https://github.com/chrisjenx/pooltime/issues/170)) ([aa08182](https://github.com/chrisjenx/pooltime/commit/aa0818255decea241125285ab2b6e18fefc6e43e))


### Bug Fixes

* **view:** opening a session leaves nothing in the shell's scrollback ([#168](https://github.com/chrisjenx/pooltime/issues/168)) ([d24d2f1](https://github.com/chrisjenx/pooltime/commit/d24d2f1b2e215d1e3f7e2c674185972a16e4565d))

## [1.24.0](https://github.com/chrisjenx/pooltime/compare/v1.23.1...v1.24.0) (2026-12-19)


### Features

* **fleet:** `pooltime fleet update` updates the server's host and every machine from any admin view ([#165](https://github.com/chrisjenx/pooltime/issues/165)) ([202138d](https://github.com/chrisjenx/pooltime/commit/202138db112df57cb63cfcab3cbfc0bb666fc995))
* **fleet:** open fleet sessions through the server, no ssh needed ([#164](https://github.com/chrisjenx/pooltime/issues/164)) ([ab77b18](https://github.com/chrisjenx/pooltime/commit/ab77b18ce73c2bd3a9a249546da6d51ab30f06eb))

## [1.23.1](https://github.com/chrisjenx/pooltime/compare/v1.23.0...v1.23.1) (2026-12-19)


### Bug Fixes

* **view:** Ctrl+V in a session on another machine pastes your clipboard image ([#162](https://github.com/chrisjenx/pooltime/issues/162)) ([560bf35](https://github.com/chrisjenx/pooltime/commit/560bf35b8ca1317fcbe65c2bbab602b6f7fa42c3))

## [1.23.0](https://github.com/chrisjenx/pooltime/compare/v1.22.1...v1.23.0) (2026-12-19)


### Features

* **fleet:** default session colours sync to every machine ([#161](https://github.com/chrisjenx/pooltime/issues/161)) ([bae6788](https://github.com/chrisjenx/pooltime/commit/bae6788548770541cf72de1d81d6b67d067c884b))
* **fleet:** MCP servers signed in on this machine move to the broker and work on every fleet machine ([#157](https://github.com/chrisjenx/pooltime/issues/157)) ([230a178](https://github.com/chrisjenx/pooltime/commit/230a17878cce827aa3c93a0898c210764413fbd3))


### Bug Fixes

* **fleet:** a repo cloned for a session is trusted in Claude Code, so the session starts ([#159](https://github.com/chrisjenx/pooltime/issues/159)) ([2d99500](https://github.com/chrisjenx/pooltime/commit/2d995000ec861b4946ce96769f711c4bedbf09cf))

## [1.22.1](https://github.com/chrisjenx/pooltime/compare/v1.22.0...v1.22.1) (2026-12-19)


### Bug Fixes

* **statusline:** repos with their own status line still show the pool line ([#156](https://github.com/chrisjenx/pooltime/issues/156)) ([17ab9f1](https://github.com/chrisjenx/pooltime/commit/17ab9f1da7f12ed48bdd36398a68bb424647f067))

## [1.22.0](https://github.com/chrisjenx/pooltime/compare/v1.21.0...v1.22.0) (2026-12-19)


### Features

* **fleet:** a machine without a session's repo clones it from GitHub first ([#155](https://github.com/chrisjenx/pooltime/issues/155)) ([d861213](https://github.com/chrisjenx/pooltime/commit/d8612131782ee913e323ecf1c3fdb6ec0b19f3bc))


### Bug Fixes

* **app:** a left swipe no longer stops a session ([#151](https://github.com/chrisjenx/pooltime/issues/151)) ([bf0c0a6](https://github.com/chrisjenx/pooltime/commit/bf0c0a60c69b5011de737a2dce5465e9ad8ece89))
* **app:** a reply is in the composer while it sends, then one bubble; a queued image shows as an image ([#148](https://github.com/chrisjenx/pooltime/issues/148)) ([eeb0e1a](https://github.com/chrisjenx/pooltime/commit/eeb0e1a3f7f432bc01fed140336b62b36f40a3bc))
* **app:** a sent reply stops showing as queued once Claude Code took it, even when written differently ([#152](https://github.com/chrisjenx/pooltime/issues/152)) ([6293947](https://github.com/chrisjenx/pooltime/commit/6293947be2f7bc616d56a2916116c1b5bab9f066))
* **fleet:** a session no longer claims ports of servers left running in worktrees inside its folder ([#147](https://github.com/chrisjenx/pooltime/issues/147)) ([b32f5ae](https://github.com/chrisjenx/pooltime/commit/b32f5ae9993ed2c698da9af26cdd19f27e0e76c0))
* **fleet:** an image reply taken at the end of a turn shows its images, not their paths ([#153](https://github.com/chrisjenx/pooltime/issues/153)) ([1386a45](https://github.com/chrisjenx/pooltime/commit/1386a45d1b556bf1320070e1bb70807e52071519))
* **view:** a failed start puts the prompt back, and an [@machine](https://github.com/machine) without the repo is caught before Enter ([#154](https://github.com/chrisjenx/pooltime/issues/154)) ([2788f7a](https://github.com/chrisjenx/pooltime/commit/2788f7abdbf38000acd84da65da49afb06f6f0b3))

## [1.21.0](https://github.com/chrisjenx/pooltime/compare/v1.20.0...v1.21.0) (2026-12-19)


### Features

* manage a pool on another machine from this one, and show status when run with no command ([#143](https://github.com/chrisjenx/pooltime/issues/143)) ([f691feb](https://github.com/chrisjenx/pooltime/commit/f691febad139be0a8924b1fc3ac4617538731177))

## [1.20.0](https://github.com/chrisjenx/pooltime/compare/v1.19.0...v1.20.0) (2026-12-18)


### Features

* **fleet:** machines update themselves to the fleet server's version ([#139](https://github.com/chrisjenx/pooltime/issues/139)) ([8086d83](https://github.com/chrisjenx/pooltime/commit/8086d83368bca2b27854c41327b3061fc7a8c6c9))
* **fleet:** new machines join config sync and get per-repo MCP sign-ins and the pool's MCP ([#140](https://github.com/chrisjenx/pooltime/issues/140)) ([a57fcd9](https://github.com/chrisjenx/pooltime/commit/a57fcd9d927dda3a25999c4eda3aac7d13ae1de3))
* **fleet:** sync per-project Claude setup: local MCP servers, project plugins, status line and hook scripts, portable memory ([#141](https://github.com/chrisjenx/pooltime/issues/141)) ([25a3278](https://github.com/chrisjenx/pooltime/commit/25a3278a90ea407568414f1ddec5ef7dea4ecefc))


### Bug Fixes

* **fleet:** a cron session that ends a tick on a question is scheduled, not needs input ([#145](https://github.com/chrisjenx/pooltime/issues/145)) ([1bf9542](https://github.com/chrisjenx/pooltime/commit/1bf95425fcbf579928bf9d12a025575eab418bff))
* **fleet:** deliver per-repo MCP sign-ins to bare-repo worktrees and repos without an origin ([#144](https://github.com/chrisjenx/pooltime/issues/144)) ([e162e15](https://github.com/chrisjenx/pooltime/commit/e162e157b0b7d0b5fda2c0e394c4938ce2dc4536))
* **statusline:** remote pool probe no longer panics; agent setup records the pool for the status line ([#146](https://github.com/chrisjenx/pooltime/issues/146)) ([a63cdbf](https://github.com/chrisjenx/pooltime/commit/a63cdbf537ff0e2872f698235c8c59ea8e9f6c51))

## [1.19.0](https://github.com/chrisjenx/pooltime/compare/v1.18.0...v1.19.0) (2026-12-18)


### Features

* **fleet:** sign in to MCP servers once, on the fleet server, for every machine ([#136](https://github.com/chrisjenx/pooltime/issues/136)) ([1702aed](https://github.com/chrisjenx/pooltime/commit/1702aed26938bb33eafdf632a140eef44a784ca6))


### Bug Fixes

* **fleet:** a failed broker write no longer releases a newly brokered name ([#138](https://github.com/chrisjenx/pooltime/issues/138)) ([5157988](https://github.com/chrisjenx/pooltime/commit/515798885d7930394166e1f7d11e8f8afb6c7fa6))

## [1.18.0](https://github.com/chrisjenx/pooltime/compare/v1.17.0...v1.18.0) (2026-12-18)


### Features

* **fleet:** sync Claude config, memory, MCP servers and secrets through the fleet server ([#134](https://github.com/chrisjenx/pooltime/issues/134)) ([0fa5608](https://github.com/chrisjenx/pooltime/commit/0fa560814aae46adfd4962588599144eb0e23788))

## [1.17.0](https://github.com/chrisjenx/pooltime/compare/v1.16.1...v1.17.0) (2026-12-18)


### Features

* **app:** attachments show once, as an inline tag in the reply ([#129](https://github.com/chrisjenx/pooltime/issues/129)) ([571ec1e](https://github.com/chrisjenx/pooltime/commit/571ec1edfa41f3bff6f5c192cebcc322a046cb37))
* move the pool to another machine safely (export --transfer, connect --remote/--direct) ([#131](https://github.com/chrisjenx/pooltime/issues/131)) ([dd0c94a](https://github.com/chrisjenx/pooltime/commit/dd0c94a652cd8d4469a7211fc70901e18a22b475))
* **view:** open a remote session's file links on the view's machine ([#130](https://github.com/chrisjenx/pooltime/issues/130)) ([b47a2be](https://github.com/chrisjenx/pooltime/commit/b47a2be4289b8ec712c56e218906af6e465ef815))

## [1.16.1](https://github.com/chrisjenx/pooltime/compare/v1.16.0...v1.16.1) (2026-12-18)


### Bug Fixes

* **fleet:** a background session keeps one id across resumes ([#126](https://github.com/chrisjenx/pooltime/issues/126)) ([dab4192](https://github.com/chrisjenx/pooltime/commit/dab4192eb851d0545d9eb94fd11706be15add2cc))
* **fleet:** setup asks before sudo and works on shared machines ([#128](https://github.com/chrisjenx/pooltime/issues/128)) ([97bcebf](https://github.com/chrisjenx/pooltime/commit/97bcebfd548d1ee4fcc20c8034b9eef2c117f4d7))

## [1.16.0](https://github.com/chrisjenx/pooltime/compare/v1.15.0...v1.16.0) (2026-12-18)


### Features

* **fleet:** clean merged worktrees' build output, cap Xcode/Gradle/cargo caches, and clean up at once on low disk ([89d3410](https://github.com/chrisjenx/pooltime/commit/89d34104e9486108c1e1e4c80bf8fb680ad5fe2e))
* **fleet:** load-aware placement by project weight, machine role, capacity and memory pressure, with the reason shown in the view and app ([89d3410](https://github.com/chrisjenx/pooltime/commit/89d34104e9486108c1e1e4c80bf8fb680ad5fe2e))
* **fleet:** one-command SSH onboarding with a server-made setup script ([#120](https://github.com/chrisjenx/pooltime/issues/120)) ([90c1fe3](https://github.com/chrisjenx/pooltime/commit/90c1fe357952c53aebf69add6d4ddcaecaf9ce87))
* **fleet:** suggested project weights from observed cost, with `pooltime server weights` and Apply in the app ([89d3410](https://github.com/chrisjenx/pooltime/commit/89d34104e9486108c1e1e4c80bf8fb680ad5fe2e))
* **view:** start, reply to, peek at and stop sessions from the command line ([#121](https://github.com/chrisjenx/pooltime/issues/121)) ([674f846](https://github.com/chrisjenx/pooltime/commit/674f84600f42612c55916c1c36cc40ffbca8584d))


### Bug Fixes

* **assistant:** honest shadow figures, accurate needs-you, keyword screen at safe ([#125](https://github.com/chrisjenx/pooltime/issues/125)) ([c6b8fb8](https://github.com/chrisjenx/pooltime/commit/c6b8fb8f048d403781706c8aafc6e2b725a52027))
* **fleet:** count a profile agent setup pointed at a pool as pooled ([#117](https://github.com/chrisjenx/pooltime/issues/117)) ([b0a7a84](https://github.com/chrisjenx/pooltime/commit/b0a7a842bcad9b25e2e290bbeeaf56a55ed0ca2c))
* **fleet:** never copy credential keys into the share, whatever [share] machine_keys says ([#116](https://github.com/chrisjenx/pooltime/issues/116)) ([a2e8bc4](https://github.com/chrisjenx/pooltime/commit/a2e8bc4e0e4421b87365662af897f6d7e79f39f1))
* **fleet:** say when a working session can't reach the model API ([#118](https://github.com/chrisjenx/pooltime/issues/118)) ([3decad6](https://github.com/chrisjenx/pooltime/commit/3decad6da679ca5a5a216f4d7020350f6038fdc6))
* **fleet:** tidy rough edges found in an onboarding rehearsal ([#122](https://github.com/chrisjenx/pooltime/issues/122)) ([70b45e5](https://github.com/chrisjenx/pooltime/commit/70b45e5c042f6357d59235e9af23ade97666c0ea))
* **view:** place a session elsewhere when the chosen machine lacks its repo, and flag an unserved profile before Enter ([#119](https://github.com/chrisjenx/pooltime/issues/119)) ([8dba84f](https://github.com/chrisjenx/pooltime/commit/8dba84ff6dceaa123c1b1909b6c8b41b7ca25aca))

## [1.15.0](https://github.com/chrisjenx/pooltime/compare/v1.14.0...v1.15.0) (2026-12-17)


### Features

* **app:** quick profile switching on the Sessions screen ([#110](https://github.com/chrisjenx/pooltime/issues/110)) ([c2e95ff](https://github.com/chrisjenx/pooltime/commit/c2e95ff8d0b8287451b379c3a322a31ecfcabc26))
* default session colours by project folder ([#112](https://github.com/chrisjenx/pooltime/issues/112)) ([67ed124](https://github.com/chrisjenx/pooltime/commit/67ed124ba4e957a29e4af93fe951c0536bf713cc))
* Fleet assistant (preview, off by default; `docs/fleet.md`, "Assistant"): the fleet server can supervise background sessions that stall. Turn it on with `[fleet.assistant] enabled = true`. Every project starts at `watch` (stalls are listed with the session's own question, no model runs); raise a project to `shadow` (it judges and shows "I would have said ..."), `safe` (it sends low-risk steps itself and holds the rest with a suggested answer) or `autopilot`, and set its care (`strict`, `normal`, `relaxed`), from the new Assistant mode in `pooltime view` (`ctrl+s`; answer an item from its card) or `pooltime view assistant level PROJECT LEVEL`. `pooltime view assistant pause` caps everything at `shadow`. The judge is a read-only `claude -p` on the session's own machine and in its own profile; hard limits (money, going public, contacting people, secrets, destructive steps, physical steps, risky deploys) and tool permissions are always held for you. Each profile is a separate tenant with its own rules file (`fleet/assistant/rules/<profile>.md`), budget, items and figures: a work profile stays `off` until `[fleet.assistant.profiles.<id>] max_level` raises it, its judge runs bill its own account, and it keeps no session text in `fleet.db` unless `store_text = true`. At `safe` and above, a session the assistant answers gets no "needs input" push and one it holds for you pushes "needs you"; below that, pushes are as before. A "needs you" push is a Needs you notification (the app's setting covers it), and a session the assistant is handling gets no reminders until it holds or lets go, counted from then. The status line adds "✻ 3 need you · shadow" for the session's profile. ([768a3db](https://github.com/chrisjenx/pooltime/commit/768a3db123b17371688607e567aa39d98f9a45a2))
* Phone app: background work. A session's background shells, subagents, monitors and MCP calls Claude Code moved to the background show their state (running, done, failed, stopped) with how long they ran, and a **Background · N running** row over the composer opens a sheet listing each with its kind, description, state, elapsed time and, once finished, its summary and result. A `<task-notification>` is never a raw message bubble any more, including one the agent cut short (a long MCP result) and one marked only `promptSource: system`: it updates the row that started the work or is a compact row of its own; an MCP task's JSON result is pretty-printed with its `tail` as output lines. MCP calls moved to the background and monitors are now linked to their reports; `TaskStop`, a subagent resumed with `SendMessage`, and `BashOutput`/`TaskOutput` reads update the work's state. ([768a3db](https://github.com/chrisjenx/pooltime/commit/768a3db123b17371688607e567aa39d98f9a45a2))


### Bug Fixes

* **app:** list every slash command and skill Claude Code offers the session ([#109](https://github.com/chrisjenx/pooltime/issues/109)) ([4a6e84e](https://github.com/chrisjenx/pooltime/commit/4a6e84e8bbff15a22083bdc4ff28aae3c2657f48))
* **assistant:** a session it answered before the push watcher saw it never pushes ([#113](https://github.com/chrisjenx/pooltime/issues/113)) ([5831112](https://github.com/chrisjenx/pooltime/commit/58311121e6107f3acab3828033c1e76d42d0240f))
* open a file name the session wrote elsewhere, and paths in its questions and plans ([#108](https://github.com/chrisjenx/pooltime/issues/108)) ([1e933f2](https://github.com/chrisjenx/pooltime/commit/1e933f29cb83d2c2e1da8a568024b0ca761f8732))
* **view:** a session opening while another starts can no longer hang the view ([#105](https://github.com/chrisjenx/pooltime/issues/105)) ([dcc1aba](https://github.com/chrisjenx/pooltime/commit/dcc1aba456ba3df7262982617893a60f382eb1ac))

## 1.14.0 - 2026-12-17

- Notifications: the phone app has **Settings > Notifications**. Needs you and Finished can each be
  switched off, and a session that still waits after you were told gets reminders every 5, 10, 15
  (default), 30 or 60 minutes, at most three, until you answer (sent by the fleet server, so they
  arrive with the app closed). Reminders come only while Needs you is on (the app disables their
  row otherwise); one held back by a push backoff or a phone's full per-device cap is sent later,
  not dropped, and reminders do not count toward that cap, so they never use up what new
  questions need. Each kind is its own category: on Android a notification channel (Needs you and
  Reminders loud, Finished quiet with no sound or banner, System for tests), whose sound and
  importance "Sound & priority…" opens; on iOS an interruption level (Finished passive) and a
  thread. Notifications stack per category (the summary itself never sounds). The fleet server
  keeps each phone's choice with its push registration (new `POST /fleet/v1/push/prefs`; the
  `push/register` answer echoes it) and sends it only what it asked for; a phone with an older app
  keeps getting everything as before, without reminders. The app counts its settings as sent only
  once the server echoed or accepted them, so an app updated before its server sends them again
  once the server is.
- Phone app: a slash command or skill you ran (`/deploy ticket-1`) shows as its command chip, not as
  the `<command-message>`/`<command-name>`/`<command-args>` tags Claude Code now records for it as
  typed by you; anything else you type still shows verbatim. A local command's output loses its
  terminal colour codes (`[2mCompacted …[22m`).
- Files a session names in a tool's hidden work folder in home (say `~/.mytool/stacks/…/page.html`)
  can open in the phone app: list the folder with `pooltime agent set --share-hidden ~/.mytool`
  (`share_hidden` in `agent.toml`; repeatable, `""` clears it) and the agent treats it like a
  folder that isn't hidden, for named files and for session work trees. Only folders directly in
  home are accepted; `.ssh`, `.gnupg`, `.aws`, `.azure`, `.kube`, `.docker`, `.config`, `.local`,
  `.pooltime`, `.codex` and `.claude*` never are (refused by `agent set`, ignored with a warning by
  the agent), and credentials and hidden folders inside a shared one stay refused. A file refused
  for being in such a folder now says which command would share it.
- Phone app: send a video or any other file (up to 100 MiB) to the session you have open. **+**
  offers Photo and File when the session's machine and the fleet server both take uploads, and
  videos and files shared into the app go to a session you pick. The file is uploaded in 4 MiB
  chunks (fine behind a proxy that cuts requests at 60 s), resumes after a dropped connection,
  and lands in the session's folder as `.pooltime-uploads/<name>`; the composer gets a line naming
  it for you to send. New fleet routes (`/fleet/v1/sessions/{id}/uploads`, `/fleet/v1/uploads/…`),
  server capability `uploads`, agent capability `uploads` (`[uploads] enabled` in `agent.toml`)
  and command `fetch_upload`. The server keeps at most 1 GiB of uploads, an hour each, and deletes
  each once fetched; git checkouts get `.pooltime-uploads/` in their local `.git/info/exclude`, and
  uploads older than a week are cleared. See `docs/fleet.md`, "Uploads from the phone app".
- Port tunnels: open a session's dev server in the phone app's in-app browser from anywhere, through
  the fleet server, with no port exposed. Agents report the ports each session's processes listen
  on (`5173 · node` under the session's title in the app); a tap opens `http://127.0.0.1:5173/` in
  the app, forwarding that port on the same number (the machine's other session ports open from the
  browser's menu), so pages, cookies, forms and websockets (hot reload) work as on the machine. Each
  connection is its own single-use tunnel over two websockets the server joins; an agent connects
  only to its own loopback, only to a port a session owns (never Claude Code's or pooltime's own)
  and only on an address that session's process listens on, unless `[tunnel] any_port = true`.
  Each machine's cookies stay apart in the app's browser. On by default
  (`[tunnel] enabled = false` turns it off); the app shows ports only when both the server and the
  machine list `tunnel`. Android only for now. Behind nginx, the tunnel paths need the websocket
  upgrade headers (see the remote-access guide). See `docs/fleet.md`, "Port tunnels".
- Rewind: the safety ref could miss a file edited in the same second it was last staged, at the
  same size, on Linux (the temporary index lost the real one's modified time, so git trusted its
  stale cache). The copy keeps that time now, and git re-reads such files as it would for the
  checkout itself.
- Phone app: notifications carry the pooltime mark (the ring and waves) in the status bar instead
  of the system's chat bubble, so they no longer look like a message from a chat app.
- `pooltime view`: the quick reply in the peek box completes as the session's own prompt does.
  `/` as its first word lists that session's slash commands and skills (its machine's and its
  repo's, then Claude Code's), and `@` lists files in the session's folder, asked of its machine as
  you type (machines whose agent cannot list files offer none). The list shows in the box under the
  reply; `Tab` or `Enter` takes one, `Esc` hides it and a second `Esc` closes the box.
- Reordering sessions quickly in `pooltime view` no longer ends in "machine … did not answer" when
  a reverse proxy rate limits the fleet server. The list still moves at once, but the view sends
  the new order 400 ms after the last Shift+↑/↓, one request per session whose place really
  changed (moving back sends nothing). An agent sends a command's result again when the proxy
  answers 429, a 5xx or nothing (after its `Retry-After`, for up to a minute; the command never
  runs twice), and a rate-limited poll or report waits the `Retry-After`. The view tries any
  request up to three times on a 429 (the proxy turned it away, so nothing ran twice) and
  otherwise says the fleet server is busy (rate limited). The remote-access guide now
  suggests a per-IP limit of at least 30 requests a second with a burst of 100.
- Phone app: swiping a session to pin or unpin it no longer loops. The swipe's action ran again
  each time the row redrew while it sprang back, and the pin it had just applied redraws the row,
  so one swipe sent pin, unpin, pin… about once a frame (a swipe to stop sent repeated stops). One
  swipe is now one action.
- Phone app: an HTML page's scripts no longer take a row above the page. While they are off, a
  small **Scripts off · Run** pill floats over the page and fades after about 4 seconds (tap it to
  run them); **Run scripts** / **Stop scripts** and **Always run scripts on** *machine* are in the ⋮
  menu. Scripts are still off by default and sandboxed as before.
- Phone app: messages sent while Claude works show up. Claude Code queues them and hands them over
  mid-turn, and the transcript now carries them (marked `queued`) where they were delivered, as
  your message with a small "queued" under it. A reply sent from the phone shows at once as a
  pending bubble ("queued · waiting for Claude" while the session works) and becomes the normal
  bubble when Claude takes it; a failed send takes it back.
- Phone app: a compaction is one collapsed row, "Conversation compacted · auto · 167.8k → 12.4k",
  like the terminal's line, instead of the whole summary as a "you" bubble. Tap it for the summary
  as markdown. Transcript entries gain `queued`, `compact_summary` and a `system` entry with
  `compact` (trigger, tokens before and after); older apps ignore them.
### Added

- One fleet agent can serve several Claude Code profiles on its machine (say `~/.claude-personal`
  and `~/.claude-work`): `claude_profiles` in `agent.toml`, set with `pooltime agent set --profile
  DIR` (repeatable) or picked at `agent join`. Every session carries its profile (`profile`,
  `profile_label` and its own `attach_cmd`), the report lists the profiles (label, default,
  missing, pooled, Claude Code version, commands), a new session can name its profile, and every
  other command acts in its session's profile. Without `claude_profiles` nothing changes. The
  protocol additions are optional on both sides, and the agent advertises a `profiles` capability.
  Profiles are kept apart: every `claude` run gets its profile's `CLAUDE_CONFIG_DIR`, an unknown
  session is an error rather than the default profile, and only the default profile is written to
  (sharing, plugin installs, join). See [docs/fleet.md](docs/fleet.md#profiles).
- `agent join` records the fleet's inference gateway (`gateway_url`) so a profile using it counts
  as pooled.
- Push notifications (with `include_names`) and Slack cards name the session's profile ("Work ·
  fix-login needs your input") when the fleet's sessions span more than one profile. Generic push
  wording never names it.

- `pooltime view` follows the Claude Code profile it is started in: `CLAUDE_CONFIG_DIR` picks the
  profile shown (unset: all), `--profile ID` and `--all-profiles` override it, and `p` switches.
  The header names the profile, counts follow it, sessions from older agents show under every
  profile, new sessions start in it (on machines that serve profiles, through a server that
  forwards it), opening a session uses its own attach command, and the pool line shows only for a
  pooled (or unknown) profile. `pooltime view --json` honours the same filter. See
  [docs/fleet.md](docs/fleet.md#profiles-in-the-view).

### Changed

- Slack (Claude Jobs): `escalate_after` is now off by default. When the pooltime app gets the
  push, Slack leaves the waiting session to it; set `escalate_after = "15m"` to get the card
  anyway after that long.

## 1.13.1 - 2026-12-14

- A new project folder under an agent's `--repo-root` can get its first session before it is a git
  repo: every folder there is offered when starting a session, not just git repos (hidden folders
  stay out).
- Phone app: an open question or plan takes the composer's place instead of stacking on top of it,
  so more of the conversation stays in view. **Reply in chat** (or the fold arrow) folds the card to
  one line and brings the composer back; a card that arrives while you type starts folded. The card
  is denser and easier to read: the question tabs share the top row with Hide, choices are 48 dp
  instead of 56 dp, a long option description shows two lines until you expand it or pick the
  option, and the card sits on the composer's surface with an accent rule instead of a faint tint.

## 1.13.0 - 2026-12-14

### Added

- Slack (Claude Jobs) no longer doubles the phone's push: when the fleet server pushes
  `needs_input` to at least one registered device of any view, a waiting session gets no Slack
  card. If it still waits `escalate_after` (default 15 min) into the wait, the card is posted once
  as the reminder; never again, and not at all once the session stopped waiting. New
  `[plugins.slack]` settings `defer_to_app = true` and `escalate_after = "15m"` (`"off"` never
  escalates). The fleet is asked through a new plugin method, `host.push` (under
  `presence:read`), cached for a minute; when it can't answer, cards post as before. Watch
  messages, thread replies, notes, the Home tab and the self-check are unchanged. `GET
  /fleet/v1/push` adds `devices`, the devices of every view together (a count only). See
  [docs/plugins-slack.md](docs/plugins-slack.md#with-the-pooltime-app-on-your-phone).

- Phone app: GIFs and animated WebPs play in the file viewer (Android 9+ through `ImageDecoder`,
  iOS through Skia's codecs), and images pinch and double-tap to zoom and pan while zoomed, never
  past their edges; another file starts fitted. Video (`mp4`, `m4v`, `mov`, `webm`, `mkv`, `3gp`)
  and audio (`mp3`, `m4a`, `aac`, `wav`, `ogg`, `opus`, `flac`) play with the platform's controls:
  Media3's ExoPlayer with its Material 3 controls on Android (play and pause, skips, a scrubber,
  mute, full screen), AVKit's player on iOS. They play from a copy in the app's private cache that
  lives while the player is on screen (at most 80 MiB of copies no player shows). A file without an
  extension is recognised by its first bytes. A file over the agent's 25 MiB cap now says "Too
  large to open on the phone (31 MB, limit 25 MB)" instead of a generic error. See
  [docs/mobile.md](docs/mobile.md#linked-files).
- Phone app: an HTML page with scripts shows a banner while they are off ("This page uses scripts —
  they're off.") with **Run scripts** and **Always for** *machine*, remembered per machine; such a
  page then opens with a **Scripts on** chip that switches them off for the page, and Settings
  lists the machines to stop it. The sandbox is unchanged: nothing is loaded from the network.

### Fixed

- Usage by project: requests from current Claude Code count for their repository again instead of
  all landing in `unknown`. Claude Code now sends its environment block (`Primary working
  directory: …`) as a `role: "system"` message after the first user turn rather than in the
  `system` field, and only the `system` field and the first message were read. Requests already
  recorded as `unknown` are not rewritten: the journal keeps only a hash of Claude Code's whole
  `metadata.user_id` (device id, account and session id), and matching it to a transcript would
  mean re-hashing every transcript's session id with each Claude profile's device id, which leans
  on Claude Code's internal JSON layout. A session still running when the daemon is updated has
  its earlier requests counted for its project too, because a request without a directory takes
  its session's; the rest leave the journal with retention.
- Pool lines show this week's use beside the rolling headroom, so an account's 7-day window
  resetting no longer looks like usage dropping. `pooltime status` and the view's header read
  `pool 3/4 ready · week 2.4 subs used (on pace 2.8) · 2.6 left now` (narrow headers shorten to
  `wk 2.4 used · 2.6 left`, and every part shortens before any is dropped), instead of the
  accounts' rolling 7-day windows summed (`7d 35% used`, which is still shown when the burn report
  can't be read). The separate `this week:` line of `pooltime status` is merged into the pool line.
  The Claude Code status line segment reads `pool 3/4 · wk 2.4 used · 2.6 left` (the rolling
  `7d 35% used` without the usage history); its cache file gains `week_used` and `left_now`.
  The MCP `pool_usage` tool answers with a `summary` (`week_used`, `on_pace`, `left_now`, `text`).
  The phone app's Pool tab shows "2.4 of 4 subscriptions used this week · on pace for 2.8" and its
  bar measures the week, with "2.6 left now" under it (it showed the rolling sum as this week's use).

## 1.12.0 - 2026-12-14

### Fixed

- Phone app and fleet agent: a file a session wrote, read or mentioned now opens from the session
  even when it is outside the machine's repos and the session's git work tree (a spec or mock in
  `~/mocks/…` answered "is not under this machine's repos, temp folders or session job folders").
  The app now says which session a file is opened from (`GET /fleet/v1/files/{machine}?path=&session=`),
  and the agent then also sends the files that session's transcript, or one of its subagents',
  names: as a `file_path`/`path`/`notebook_path` of a tool call (Write, Edit, Read, …), a file a
  tool answered with, or a path in the text of a message or tool result (relative ones resolved
  against the session's folder). An HTML page it names brings only the stylesheets, scripts, images,
  fonts and media its own markup names (and the `url(…)`s of a stylesheet it names), from inside
  its own folder; a file of another type behind an asset's name is refused. Such a file must be in
  your home folder, through no hidden folder or hidden file at any depth (`~/.ssh`, `~/.config`,
  `~/src/app/.cache`, …), outside `~/Library` and the Claude and pooltime folders; credentials stay
  refused wherever they are, links are resolved first, and the open file is checked again where it
  really is. The agent reads
  each transcript once and then only what is appended. A refusal now says why ("not referenced by
  this session and not under …", or "referenced by this session but …"). Older apps and the
  desktop view, which send no session, get today's behaviour. The agent and the app also refuse
  more credentials files everywhere: `*.env`, `.envrc`, `.dev.vars`, Terraform state and
  variables, cloud credentials JSON, `.pgpass`, shell histories, password vaults (`*.kdbx`,
  `*.1pux`, 1Password bundles) and password managers' exports (Bitwarden, LastPass, 1Password,
  KeePass, `*passwords*.csv`), `*.ovpn`, `*.ppk`, `*.asc`, `*.gpg`, `*.p8`, and browsers' saved
  logins and cookies. See
  [docs/fleet.md](docs/fleet.md#files-from-remote-sessions).

- Fleet agent: the cache of what named HTML pages and stylesheets refer to also stops at 64 MB of
  paths (it kept up to 256 files whatever their size), dropping the least recently used first, and
  a page rewritten at the same size with its old modification time set back (`touch -r`) is read
  again (its change time is now part of the cache key).

## 1.11.0 - 2026-12-13

### Added

- Fleet: rewind a session to one of its earlier prompts, as Claude Code's Esc Esc does: the
  conversation, the code, or both. `GET /fleet/v1/sessions/{id}/rewind-points` lists the prompts
  of the live conversation with the files a code restore would change;
  `POST /fleet/v1/sessions/{id}/rewind` does it on the session's machine with Claude Code's own
  `--rewind-files` and `--resume-session-at`, after stopping it and keeping a git checkout's work
  tree (with any ignored files the restore touches) in a `refs/pooltime/rewind/…` safety ref, and
  answers with the prompt to edit and send. A running turn needs `force`; a reply, stop or
  removal of the session waits while it is rewound, until Claude Code's background service has
  it back (a reply then waits while it loads). If a step fails, the error says what was done and
  names the safety ref. Prompts from before the last compaction can't be rewound to (Claude Code
  refuses them). Tested with Claude Code 2.1.346 (`[rewind]` in `agent.toml` turns it off or
  allows other versions). See [docs/fleet.md](docs/fleet.md#rewinding-a-session).
- Phone app: rewind a session from the phone, as Claude Code's Esc Esc / `/rewind` does. **Rewind…**
  in the session's menu, or a long press on one of your prompts and **Rewind to here**, opens a
  sheet of your prompts, newest first, with their time, how many files changed since and whether
  images came with them (prompts that can't be rewound to are greyed with the reason). Then pick
  **Restore code and conversation**, **Restore conversation** or **Restore code** (one a prompt
  doesn't allow says why) or **Never mind**. Code modes first show the files that will be restored
  and deleted, warn about files the git safety ref won't hold, and mention the ref; a session
  mid-turn asks for **Stop and rewind**. A line under the bar shows the rewind running (it can take
  minutes; the session stays usable, and leaving it does not cancel it); afterwards the
  conversation reloads at the cut, the prompt is back in the composer to edit (its images are not:
  the app says so; text typed meanwhile is kept, with **Use rewound prompt** to swap it), and the
  safety ref can be copied. A failure shows the agent's whole message; no answer at all (a dropped
  connection) says the rewind may still be running or done. A machine whose agent or Claude Code
  can't rewind says why instead. A reverse proxy needs a 10-minute read timeout for it. See
  [docs/mobile.md](docs/mobile.md#rewinding-a-session).

### Changed

- Phone app: no navigation rail on an unfolded foldable, a tablet or a phone in landscape: the
  Sessions, Chat and Pool switcher is a short bar under the list pane only, as it is under the list
  on a phone, so the open session gets the width back and keeps the full height. Sessions shows a
  badge with the number of sessions waiting for you. Settings stays in the session list's top bar.
- Phone app: a session's title gets the row's full width and up to two lines before it is cut off;
  the age moves to the line under it with the machine, folder and PRs.
- Phone app: a session's colour is a solid bar down the leading edge of its row (it was a small dot
  beside the name), and shows beside its name in the session's header too. The colours are tuned
  per theme so each stays at least 3:1 against the background and a selected row.

### Fixed

- Phone app: scrolling up through a long session keeps loading earlier messages. Before, one page
  loaded at the top and the next only after scrolling down and up again, and the rows being read
  jumped down as the page went in above them. Now pages load while you are near the oldest message
  (and keep loading while you rest at the top, until the screen is filled or the session's start is
  reached), what you are reading stays in place, a line at the top shows "Loading earlier
  messages…", and a failed page says so with Retry instead of silently stopping.
- Fleet agent: a reply from the phone or a view no longer takes seconds while the Mac is busy
  (3 to 8 seconds under heavy builds, now a few milliseconds). Two causes: launchd ran the agent
  service at a low priority (a job with no `ProcessType` gets 20, not 31), and every reply
  started `claude agents` (inheriting it) to find the session's job. The service is now
  `Interactive`, and a reply finds the job from Claude Code's job files, listing only when they
  don't name it or the job turns out not to run. Run `pooltime agent service install` (and
  `pooltime server service install` for a fleet server) again to update an installed service.
- Pool service (macOS): `pooltime serve --supervise` now runs as an `Interactive` launchd job too.
  Without a `ProcessType` launchd ran it at priority 20 instead of 31, behind a busy Mac's builds,
  while it sits in every Claude Code request. Run `pooltime service install` once to apply it
  (`pooltime update` alone moves the service in place and keeps launchd's old settings);
  `service install` also counts a loaded job that launchd doesn't run as interactive as
  changed.
- Fleet agent: one log line per reply says how long each step took and what Claude Code's
  background service answered to each try (`codes=[ESTARTING×3 0–1ms, ok 0ms]`), never the
  text.
- Fleet: a session whose turn has ended while the subagents, background shells or MCP tasks it
  started are still running now shows as Working (with "waiting on …") in `pooltime view` and the
  phone app, not Completed. Claude Code marks such a session `done`; the agent now reports its
  pending work either way. The phone's "finished" notification waits for that work too.

- Fleet: a session's transcript (the phone app's conversation view, pages and peek) no longer
  shows turns that were rewound away, whether by Esc Esc in Claude Code or by pooltime. Claude
  Code keeps them in the file as a dead branch; the agent now follows the live conversation (and
  the side branches parallel tool calls make). A view watching a session when it is rewound
  starts over from the newest page. Each transcript is indexed once and then read only where it
  grew, so a 300 MB transcript costs a few hundred milliseconds once.
- Fleet: a reply sent while a rewound session restarts no longer fails with "the session is being
  rewound" when the restart is slow. The rewind lets replies through as soon as Claude Code's
  background service has the restarted session, and a reply then waits while it loads instead of
  queueing a second restart (a prompt queued during a restart can be lost). Stops and removals
  wait the same way.
- Fleet agent: a reply to a session that is restarting waits for it (was 12 seconds) until the
  reply's own limit of 50 seconds, which covers waiting for a rewind too. It always answers
  before the server's minute is up, so a view never times out on a reply that may still be
  delivered (and sends it twice when tried again).
- Fleet: a rewind reads the session's state again just before it stops it (a turn started
  meanwhile needs `force`), its safety ref keeps files whose names look like git pathspec magic
  (`:foo`), git's "not a git repository" is read in English whatever the locale, and reading the
  prompts and checking the cut have time limits (the server now waits up to 9 minutes for a
  rewind).

## 1.10.0 - 2026-12-13

### Changed

- Phone app: no system notifications while the app is in the foreground (any screen or tab, split
  screen too): a session that starts waiting gives a haptic tick and a short "… needs you" banner
  with Open instead, and nothing at all for the session on screen. In the background notifications
  work as before. Coming back to the app clears the notifications (the app's own and remote
  pushes) of sessions that no longer wait. A remote push that arrives while the app is open is not
  shown, on Android or iOS.
- Phone app: background work is one compact row per item in the conversation, whatever started it:
  subagents (Agent/Task), background shells (Bash with `run_in_background`), Monitor, Workflow and
  MCP tools. Each row has an icon for its kind, a label, its state (a spinner while running) and
  how long it took; a tap opens its input and output, with JSON pretty-printed and folded. The
  `<task-notification>` that reports a background job's end joins its start (by tool-use id or the
  task id in the start's result) instead of showing as a message from you. Back-to-back runs of
  tool calls join into one group.
- Phone app: Claude Code's harness messages are no longer shown as your messages: system reminders
  are hidden, slash commands read "/cmd args", command output and errors, "Request interrupted"
  and agent messages get their own quiet rows. Prompts queued from the phone stay your bubbles.
- Phone app: the question card renders the question, the option labels and their descriptions as
  markdown with links (a file path opens the file). Rows are taller, the card scrolls inside a cap
  so the conversation stays visible, and Submit is a full-width button ("Submit (1/2)" until every
  question has an answer).
- Phone app: sending a message while Claude is waiting on its question now asks first ("Send as the
  answer" or Cancel): Claude Code takes the next message as the question's free-text answer. The
  composer's hint says so. The card and the composer never share text.
- Phone app: what is live shows: in the list the dot of a working session pulses while its turn runs
  (still for idle, scheduled and finished ones), running work rows show a spinner, and the end of
  the conversation shows "Working…" while Claude's turn runs. All of it stays still with animations
  turned off (Android's animator scale, iOS Reduce Motion).

### Added

- Phone app: file links open from anywhere in a session: markdown, tool calls, command output and
  results, and the question card. Paths may be absolute, `~/…`, `file://…`, relative to the
  session's folder (`./`, `../`, `src/a.rs`), quoted with spaces or with escaped spaces.
- Phone app: the file viewer shows each kind as itself: HTML as a page (the stylesheets, images and
  fonts in its own folder inlined, never dotfiles, secrets or files elsewhere; no network; scripts
  off unless turned on from the menu, and then a web link opens only after showing its full
  address; links between pages open in the viewer) or as source; SVG; images; PDF; markdown; code and text (long files
  show their first part). Design files (Sketch, Figma, Pencil, Photoshop and the like) and other
  binaries get a card with their size and Open with… / Share, and "View as text".
- Phone app: a session opens on the copy of its conversation kept from last time (the newest 150
  entries, kept unencrypted in the app's private cache and removed when the phone leaves the fleet)
  while the live one loads, and the conversation is parsed and laid out off the main thread.

### Fixed

- Phone app: the keyboard no longer comes back by itself after viewing an image or a file, the
  photo picker, or switching apps. It returns only if you were typing when you left.
- Phone app: an attached or shared image's `[Image #n]` goes where the cursor was (on its own
  line), not at the end of the text. The cursor is kept through the photo picker and when the app
  is closed in the background.
- Phone app: opening a file is retried when the server's rate limit answers 429, after the wait
  it asks for.
- Fleet agent: files in a live session's git work tree open from the phone even when it is not a
  registered repo (only inside the home folder, never a dot-folder or `~/Library`, never Claude's,
  Codex's or pooltime's folders), and `~/` paths work. Keys, credentials, `.env` files and
  `.git/config` are refused under every root ("refused: sensitive file"), and a file is opened
  once and checked again by what was opened (no special files, no swapped symlinks).
- Fleet agent: a subagent's background tasks no longer look like they run forever: Claude Code
  marks their notifications as meta rows, which the agent now passes on. Who wrote each user row
  is passed on too, so text you typed that contains harness tags shows as you typed it.
- Fleet agent: opening a very large session's transcript is several times faster (the first page
  of a 120 MB transcript: 130 ms to 18 ms).

## 1.9.0 - 2026-12-13

### Changed

- Phone app: the composer is laid out like the Claude and ChatGPT apps. The text field takes the
  whole width with small insets and no outlined box, and grows to the same cap as before; a slim
  row under it holds attach, the mic (and, in chat while typing, the model) on the left and Send on
  the right. Drafts, `/` and `@` completions, image chips, the full-screen editor and large-text
  behaviour are unchanged. Both composers (session replies and chat).
- Phone app: a waiting question (`AskUserQuestion`) is answered like Claude Code's own dialog:
  radio buttons for one choice, checkboxes for several, an "Other" choice with its own text, then
  Submit. Several questions in one call go one at a time behind tabs (their headers); Submit sends
  every answer once each has one. What is picked survives folding and rotating. The card also
  shows while Claude Code's job file still says "working", which it often does while a question is
  open (before, the card waited for "blocked" and the question showed only as a list of options in
  the conversation).
- Phone app: when Claude ends its turn by listing a few short options in plain text and asking
  which one (a numbered or bulleted list next to a closing question), the options show as chips
  over the composer; a tap puts the option in the reply.
- Phone app: no more "Reply sent" / "Answer sent" note after a reply; it shows in the conversation
  at once. Errors are still shown.
- Phone app: on Android the composer's mic is a setting (Settings, Voice input). **Keyboard**, the
  default, adds no mic of the app's own: the keyboard's mic key dictates, and on Gboard that is
  where its Rambler voice typing lives (no app can start Rambler from outside the keyboard).
  **Built-in** keeps the previous mic button that opens the system speech recogniser.

### Added

- Phone app: when the list and the detail sit side by side (an unfolded foldable, a tablet, a
  phone in landscape), a handle between them drags to make the conversation wider or the list
  wider. The list stays between 240 dp and whichever is smaller of 60 % of the width or what
  leaves the detail 320 dp; a double tap on the handle (or the "Reset pane widths" accessibility
  action) goes back to the default. Where it was left is kept per window size and posture, so an
  unfolded foldable and a tablet each keep their own.
- `pooltime view`: the header shows the pool beside "New sessions": accounts by state, time to
  empty, and weekly and 5-hour usage, the same numbers as `pooltime status`. It turns rose when an
  account needs signing in and amber when capacity is low. It is read every 30 s from the fleet
  server's pool (admin token) or else this machine's daemon, and shortens to fit narrow
  terminals. `pool_status = false` in `view.toml` turns it off.
- `pooltime view`: in a prompt or quick reply of more than one row (lines or wrapping), `↑`/`↓`
  move the cursor between rows, keeping its column, as in Claude Code's prompt. On the first row
  `↑`, and on the last row `↓`, move in the list, where Claude Code would step through its
  history.

### Fixed

- Fleet: a session's PRs list their title and state again. They came only from Claude Code's PR
  status cache, which holds only the PRs Claude Code looked up itself and can go days unwritten.
  Every PR opened since its last write showed as a bare grey number. The agent now asks GitHub
  for PRs the cache does not know, and re-checks open ones: one `gh api graphql` query per
  repository covers up to 50 PRs, a few queries per background round. Until a PR is known the
  view shows a dim `…`, followed by why when the lookup fails (`gh not signed in`,
  `rate limited`, …).
- `pooltime view`: `Enter` on an inline rename (`Ctrl+R`) left unchanged no longer writes the
  old name back over a name the session gave itself meanwhile. Tests now cover that a session
  renaming itself, or moving in the list, leaves the name being typed alone.

- Phone app: code blocks, edit diffs and command output never wrap their lines: each line stays
  whole in the monospace font and the block scrolls sideways. Fences longer than three backticks
  are recognised.
- Phone app: fast typing in a session's reply no longer loses keystrokes (a late update of the
  saved draft could put back older text).
- Phone app: with the list and an open session side by side (an unfolded foldable, a tablet, a
  phone in landscape), back closed the app instead of going back. It now clears the session, so
  the detail pane shows its placeholder, and only back from there leaves. A chat open beside the
  chat list goes back to that list (it went straight to Sessions), and a linked file returns to
  its session.

## 1.8.2 - 2026-12-12

### Fixed

- Fleet view: `/` commands and skills are suggested after `@machine` / `@repo` targets too
  (`@app /resume`), not only at the very start of the prompt; the targets are taken out when the
  session starts, so the command is still the prompt's first word.
- Fleet view: a session just started from the prompt (Enter or Opt+Enter) no longer shows twice
  for a moment. The agent's jobs-folder watcher can report the new session while `claude --bg`
  is still running (Claude Code writes the session's file 0.06-0.23 s before `--bg` returns), so
  that report cannot carry the start's ref yet. Until the start is answered, the view now takes
  a session that is new since the start, on its machine and under the name it was started with,
  as the starting row's session, so one row shows at every step.

## 1.8.1 - 2026-12-12

### Fixed

- Fleet view: one click on a session opens it (a group header folds). Before, the first click
  only selected the row, so it took a double click.
- Fleet view and phone app: a session Claude Code calls working while it does nothing no longer
  spins under Working. The agent reads the session's status, `tempo`, pending tasks (`inFlight`)
  and how recently its transcript was written, and reports what it is really doing: running a
  turn, waiting on background work (`waiting on 2 subagents`), parked until a scheduled wake-up
  (`next wake-up daily 08:17`, from its latest cron not cancelled), or idle. Pending background work
  (subagents, shells, MCP tasks such as a CI watch) counts as working however quiet. Sessions waiting on a wake-up list in a new Scheduled group below
  Completed (also done sessions that will wake up again, which no longer push "finished" each
  cycle), idle ones in a new Idle group below Completed (finished sessions may want cleaning up first); both show in the counts,
  match `s:idle` / `s:scheduled`, and no longer count as load for placement. A working session
  whose status is `waiting` lists under Needs input, as the push already treated it. Older
  agents are grouped by state as before.

## 1.8.0 - 2026-12-12

### Fixed

- Fleet view: opening a session that is slow to draw shows an opening screen (its name, the
  machine and what it is waiting for) instead of the bare terminal, then the session in one frame
  once its prompt box is drawn. Esc on the opening screen, or within 0.3 s of the session
  appearing, goes back to the list and never reaches the session; other keys typed there are
  dropped so nothing acts on a dialog you can't see. Claude Code's terminal queries that don't
  depend on the screen still reach the terminal at once. A screen that never settles is shown
  after 3 s.
- Phone app: content padding and clipping sweep. Large text (font scale 2.0), phone landscape
  (navigation rail, capped question and plan cards that scroll), camera cutouts, the keyboard,
  readable markdown tables, composer image chips and top bars that keep their margins.
- Store: refuse to open a file at the database path that is not a SQLite database. Before, if the
  file was replaced while another process still had the old database's `-wal` open, SQLite read
  the header from that WAL, so a new worker could report ready on a foreign file and a later
  checkpoint would write into it.
- Fleet view: starting a session is as quick as in `claude agents` and shows one row. The agent
  reads the new session from its job file instead of a full `claude agents` listing (which scans
  every session's transcript) and answers with its row; the server lists that row at once and the
  view swaps its placeholder for it by the start's own id (`client_ref`). `Opt+Enter` opens the
  session as soon as the answer is in: about 0.3 s after the key on a test machine, against 4.5 s
  before when `claude agents` took 4 s. Several starts at once each keep their own row. A start
  or reply handed out again after an agent restart, or to a second agent on the same home, runs
  once. A session the view can't open yet is waited for up to 30 s (8 s before) and then named in
  the status line instead of dropped silently. Snapshots go out as soon as something changes
  (still at most 4 a second). Older agents, servers and views keep working as before.

## 1.7.0 - 2026-12-12

### Added

- Fleet: system-trust join codes for a server behind a TLS-terminating reverse proxy with a public
  certificate. `pooltime server add-machine/add-view --trust system --url https://HOST` prints a
  `ptj2.` code without a certificate fingerprint; `agent join`, `view join` and the phone app then
  verify the server with the system trust store and the host name, and save `trust = "system"`.
  Pinned (`ptj1.`) codes, files and behaviour are unchanged, a pinned code never decodes as a
  system-trust one, and older clients refuse `ptj2.` codes instead of joining another way.
- Fleet: remote push notifications (`[fleet.push]`, off by default). The fleet server sends a
  Firebase Cloud Messaging push to the phone app when a session starts needing input or
  finishes, through the owner's own Firebase project. Generic lock-screen wording unless
  `include_names`; never transcript text. Rate limited per device, session and event, and capped
  per device. New routes `GET /fleet/v1/push`, `POST /fleet/v1/push/register` and
  `/fleet/v1/push/unregister` for views; device tokens live in `fleet.db` and go with
  `pooltime server revoke`. `pooltime server push-test VIEW` sends a test notification.
- Remote access guide (`docs/remote-access.md`): Tailscale or another mesh VPN first, or a reverse
  proxy (Traefik, Caddy, nginx) with TLS passthrough (pinned codes) or TLS termination (system
  trust), what is safe to expose, and a decision tree for coding agents (also in `llms.txt`).
- Phone app M5 (`docs/mobile.md`): Navigation 3 with a back stack per tab and predictive back;
  foldables, tablets and iPad (list and detail side by side, hinge and tabletop aware); a composer
  that grows and opens full screen, with drafts kept per session and chat; back-to-back tool calls
  grouped in the transcript; pooltime's colours; pinned and searchable chats, quote-reply, swipe
  actions on sessions, app shortcuts, sharing into a session or chat, and dictation.

### Fixed

- `pooltime view` (and the phone app and plugins) list only background sessions, as `claude agents`
  does: terminal sessions and `claude -p` runs started by scripts no longer show as Working rows.
- `pooltime view`: the session's colours and status line are no longer garbled after opening it
  (our frame markers could land inside the session's escape sequences, printing e.g. `136;136m`).
- `pooltime view`: terminal replies are dropped only when stray and only whole, so a reply split
  across reads is never typed into the session, keys that look like replies get through, and the
  session's own terminal queries are answered.
- Fleet: files a background session links to in its own job folder (`<Claude config
  dir>/jobs/<id>/`, such as screenshots in its `tmp/`) open in the phone app and the view. The
  agent serves them only for sessions it reports right now, resolves symlinks first, and still
  sends nothing else from the Claude config dir.

## 1.6.0 - 2026-12-12

### Added

- pooltime for Android and iOS (preview, `apps/mobile`, `docs/mobile.md`): a phone app that joins
  the fleet as a view (scan or paste a join code; the server's certificate is pinned, the token
  kept in the Keystore or Keychain). Sessions from every machine, live: the session screen is its
  transcript, streamed as it happens, with Claude Code's tools drawn natively (commands and output,
  edits as diffs, todo lists, subagents, questions as a sheet you answer with a tap), a composer
  with `/` commands and `@` mentions, image attach, and linked files opened in the app. Start,
  stop, pin and rename sessions. Chat with Claude through the pool (admin views), pool status and
  runway, and a notification when a session starts waiting while the app is open.
- `pooltime server add-view NAME --qr` also draws the join code as a terminal QR code (on
  stderr; stdout still has only the code), for the phone app to scan.
- The fleet server's pool passthrough accepts chat inference from admin tokens:
  `POST /fleet/v1/pool/v1/messages` (streamed) and `GET /fleet/v1/pool/v1/models`. The request
  reaches the pool as the fleet client `view:NAME` (shown in the journal), never with the
  management key. View tokens still get a 403.
- An idle `/fleet/v1/events` stream sends an SSE comment (`: keepalive`) every 15 seconds, so
  clients that time out silent connections can tell a live stream from a dead one.
- Fleet: live session transcripts for views. `GET /fleet/v1/sessions/{id}/transcript` streams the
  newest messages and then each new one as the session writes it (SSE, pushed by the agent while a
  view watches; no polling across the network), `…/transcript_page` pages back (and into
  subagents), `…/files?q=` lists the session folder's files for `@` mentions. Messages are
  masked like peek and capped.

### Fixed

- A plugin's last log lines (its goodbye, or why it crashed) are written to its log before the
  host reports it stopped; they could be lost before.

## 1.5.0 - 2026-12-11

### Added

- Fleet mode (preview, `docs/fleet.md`): run and watch Claude Code sessions across machines.
  `pooltime server` knows every machine and session and places new ones; `pooltime agent` on each
  machine reports its sessions and runs the server's commands (start, stop, remove, pin, rename,
  reorder, reply); `pooltime view` is a terminal copy of Claude Code's `claude agents` with every
  machine's sessions in it (state, folder and machines screens, peek and quick reply, `@` and `/`
  completions, image paste, mouse, PR links, file links served from other machines). Joining uses
  one-time codes and a pinned self-signed certificate. The fleet server can run inside
  `pooltime serve` (`[fleet] enabled = true`), handing each machine its own proxy key.
- Fleet commands are acknowledged: the server keeps each command until the agent confirms it and
  hands unconfirmed ones out again, and agents skip duplicates, so a lost poll answer no longer
  loses a command. Older agents and servers still work together.
- `pooltime agent service install --headless`: runs the agent as a launchd daemon (or a lingering
  systemd user unit) so a headless machine reports from boot without anyone logged in.
  `--name NAME` lets a second agent (say, a sandbox with its own `POOLTIME_HOME`) run beside the
  first.
- Mac mini rollout runbook (`docs/fleet-rollout.md`) and Ansible playbooks (`deploy/ansible/`)
  for bootstrapping, joining, configuring and revoking fleet machines.
- Plugins (preview, `docs/plugins.md`): integrations run as separate programs in any language,
  supervised by the daemon (restart with backoff, `logs/plugin-NAME.log`), speaking a versioned
  JSON-RPC protocol over stdio. They get session events from every fleet machine (or this machine
  without a fleet), can peek at a session's open question, latest text and tool calls, and, with
  the owner's grant, reply to, stop or start sessions. Capabilities are declared in the plugin's
  manifest and enforced by pooltime; secrets are file or Keychain references, never values; each
  plugin has its own key-value store. `pooltime plugin list|install|enable|disable|logs|run`.
  Example plugin: `examples/plugins/session-log`. Rust plugins can use the `pooltime-plugin` crate.
- Claude Jobs, a built-in plugin (`docs/plugins-slack.md`): a Slack DM card for each Claude Code
  session on any fleet machine that waits on you, with its latest message and question; answer
  with buttons, a form or a thread reply, stop, dismiss or watch sessions, and start new ones from
  the app's Home tab. Reminders, quiet hours from Slack's Do Not Disturb, and cards removed once
  the session moves on. Migration from a standalone Slack notifier is in the guide.
- Fleet: agents answer a new `peek` command (`POST /fleet/v1/sessions/{id}/peek`): the session's
  open question, what it said since your last message, its recent tool calls (summaries, redacted,
  never output), images it mentioned and whether a terminal has it open. New sessions can name a
  model (`model` on `POST /fleet/v1/dispatch`; placed only on agents that support it, so an older agent never quietly uses its default).

### Changed

- `pooltime view` opens a session about three times faster (keeps a ready ssh connection per
  machine, no fixed resize pause) and leaves it with `claude attach`'s own detach key, never by
  hanging up or killing it, so leaving (or the view quitting or crashing) never interrupts or
  restarts the session. The cursor stays on the session you picked when the list changes.

### Fixed

- `pooltime view`: the inline rename (`Ctrl+R`) shows the cursor in the name being edited.
- `pooltime agent set --claude-config-dir ""` clears the setting as documented, and
  `accounts add --from-codex-auth` without a value works again.

## 1.4.0 - 2026-11-25

### Added

- Request bodies are compressed on the way upstream, cutting upload bandwidth on long
  conversations (Claude Code resends the whole conversation every turn) by roughly 5-10x:
  gzip to `api.anthropic.com`, zstd (level 3, as the Codex CLI sends) to the ChatGPT Codex
  backend. Only bodies of 1 KiB and up are compressed. On by default; turn off with
  `anthropic.compress_requests = false` / `openai.compress_requests = false`. If an upstream
  refuses the coding (415, or a 400 naming it), the request is resent uncompressed and
  compression stays off for that provider until restart, so no request fails because of it.
- Clients may send `Content-Encoding: gzip` or `zstd` request bodies to pooltime; they are
  inflated (within the usual body limit) before routing. Other codings get a 415.

## 1.3.2 - 2026-11-20

### Added

- `pooltime unlock`: prints a one-time code (e.g. `K7Q2-9XMB`) that turns an already open
  read-only dashboard tab into a managing one: type it into the Unlock field at the top of the
  page, instead of opening a new tab with `pooltime open`. Codes work once, for 5 minutes, and
  five wrong tries cancel them. Only a caller with the management key can get one
  (`POST /api/v1/session/code`); the dashboard redeems it at `POST /api/v1/session`. The Unlock
  field still accepts the management key too.

### Changed

- The dashboard's management session now lasts 30 days instead of ending when the browser quits,
  so a bookmarked dashboard keeps its Re-login, routing and settings controls across browser
  restarts. `pooltime open` renews it; it stops working if the management key changes (to end
  every dashboard session, delete `run/mgmt.key` and run `pooltime service restart`).

### Fixed

- The read-only dashboard no longer leaves you stuck on an account that needs login: the account
  card and the "needs login" banner now say to run `pooltime unlock` and enter the code to sign in
  from the page (the Re-login buttons only appear when managing).

## 1.3.1 - 2026-11-19

### Changed

- `pooltime service install` over a running service no longer stops it when it does not have to.
  If the definition it would write is unchanged and the supervisor can replace itself in place
  (1.3+, running that binary, listening where `config.toml` says), it moves the service onto this
  binary without closing the port: the supervisor replaces itself (`SIGUSR2`, as `pooltime
  update` does) when its version differs, a new worker takes over when only the worker's does,
  and when both already match it still replaces itself in place, so a rebuilt or reinstalled
  binary of the same version is what runs. It prints the versions and checks them, including
  that the upgraded supervisor listens on the `host`/`port` in `config.toml`; a refused upgrade
  or a mismatch exits 1 with the service still serving, never falling back to a stop and start.
  See [Install](docs/install.md#background-service).
- `service install` no longer does a full restart just to apply `config.toml` edits: the new
  worker it starts reads them (as after `pooltime service restart`, the usual way to apply
  them). Only a changed `host` or `port` still needs, and gets, a full restart.
- When a full restart is needed (changed definition, binary path, host or port, a supervisor
  from before 1.3), `service install` says why and warns that new requests get errors while the
  old daemon drains; on a terminal it asks first, and without one it needs `--yes`. A fresh
  install (nothing running) never asks. `--restart` forces the full restart.
- `run/supervisor.json` records the supervisor's listening address (`listen`).

## 1.3.0 - 2026-11-19

### Added

- Usage by project and session: which repositories and Claude Code sessions are eating quota.
  Each request counts for the git repository it works in, taken from the working directory in
  Claude Code's system prompt (a request without one takes its session's). Subdirectories and
  worktrees count as their repository; requests with no working directory count as `unknown`. For the last
  24 hours, 7 days or 30 days you get, per project and per session: requests, input/output/cache
  tokens, share of all tokens, the accounts that served them, and an estimate of the 7-day quota
  used. The estimate takes each account's sampled usage in the range and splits it by weighted
  tokens; it is `null` when there is no usage history. It is available in:
  - the dashboard's new **Projects** view (sortable tables, most usage first),
  - `GET /api/v1/analytics/projects?range=24h|7d|30d` (management key),
  - the MCP tool `usage_by_project`,
  - a `top projects 24h: ...` line in `pooltime status`.

  Only a hash of each request's working directory and, per directory, the project name and a hash
  of its path are stored, locally (schema v5: `journal_requests.cwd_hash`, `cwd_projects`), never
  the path. The filesystem lookup runs in the background, never on the request's path. They are pruned along with the journal.
  See [Dashboard](docs/dashboard.md#reading-the-projects-view).

- `pooltime update`: installs the latest release the way pooltime was installed (`brew upgrade
  chrisjenx/tap/pooltime` for Homebrew, the release's install script for a binary in a directory
  you can write such as `~/.local/bin`; for `cargo install` and development builds it prints what
  to run and exits 1), then moves the running service onto it without closing the port, the
  supervisor included. `--check` reports the installed, latest and service versions and changes
  nothing; `--yes` skips the question (required without a terminal). Already on the latest
  release, it still moves a service that runs an older version.
- The service's supervisor replaces itself in place on `SIGUSR2` (what `pooltime update` sends):
  it checks the new binary, `exec`s it in the same process (the pid launchd/systemd track stays,
  the listening socket and the worker are kept), then hands over to a worker from the new binary
  like `service restart`. In-flight requests finish on the old worker, nothing is refused. If the
  new binary cannot take over (an older one, or a `config.toml` that does not load) or the
  `exec` fails, the running service keeps serving as it was and the error is reported.
  `SIGHUP` / `service restart` still replace only the workers. Workers ignore `SIGUSR2`.
- `pooltime accounts export <file>` and `pooltime accounts import <file>` move a pool to a new
  machine without signing every account in again. The export holds every account's sign-in,
  identity, priority and weights, plus `config.toml` (without the old machine's Claude Code
  profile paths) and `models.toml`, encrypted with a passphrase as an
  [age](https://age-encryption.org) file (scrypt + ChaCha20-Poly1305). The passphrase is asked
  for without echo (twice on export), or read from `--passphrase-file` /
  `POOLTIME_EXPORT_PASSPHRASE`; never from a command-line argument. The file is written 0600 and
  never replaced without `--force`. Import skips accounts and settings that already exist unless
  `--replace` (which keeps this machine's sign-in when the exported one had expired), leaves out
  sign-ins that had already expired (those accounts are listed for `accounts login`), keeps
  this machine's `host`, `port` and `proxy_key` unless `--replace-network-settings`, checks
  everything before the first write, and works with or without a running daemon. The file
  holds live refresh tokens: delete it after importing, and stop the old pool, since two
  machines refreshing the same sign-in log each other out. See [Accounts](docs/accounts.md#move-the-pool-to-a-new-machine).
- Runway forecast: will the pool's weekly (7-day window) quota last until capacity comes back?
  From the pool's burn rate over the last 24 hours and each usable account's 7-day headroom and
  own reset time (an account resetting soon adds capacity), pooltime projects when every usable
  account is spent and compares that with the next reset. `pooltime status` shows a `runway:`
  line, the dashboard's weekly burn panel shows it too, the MCP `pool_usage` tool and
  `GET /api/v1/analytics/burn` return it as `runway`, and while it is at risk the status line
  segment adds `⚠ 7d out ~14h early`. See [Runway forecast](docs/relogin.md#runway-forecast).
- Runway alert: a desktop notification when the pool is projected to run out at least
  `alerts.runway_warn_hours` (default 6; `0` turns it off) before the next reset, at most once
  per reset cycle: "At the current rate the pool runs out ~14h before the next reset (Thu 09:00)".
  Only a shortfall within the next 7 days warns (one further out is shown only), and nothing
  warns until there is a full day of usage history (the forecast is marked low confidence
  until then).
- `pooltime doctor` notes (`i voice`, never a failure) that Claude Code's `/voice` dictation is
  unavailable in pooled sessions (Claude Code turns it off while `ANTHROPIC_AUTH_TOKEN` is set,
  and voice audio goes to api.anthropic.com directly), and suggests the OS dictation instead.

### Changed

- `pooltime doctor`'s service line shows the supervisor's and worker's versions and warns when
  either is older than the binary you run (with `pooltime update` as the fix). Its release check
  now suggests `pooltime update`.

### Fixed

- An empty pool's weekly burn read `-0.0 subs used`; it now reads `0.0`.
- A desktop notification could fail to start with "text file busy" when the notifier program had
  just been written (seen in tests); starting it is now retried briefly.

## 1.2.1 - 2026-11-15

### Fixed

- Log files now stay within `retention.logs_max_mb` while the pool runs. Old logs were only
  pruned when the daemon started, and since 1.1.0 the service's worker runs for days, so
  `~/.pooltime/logs` kept growing past the cap until the next restart. The running pool now also
  prunes them every hour (files older than `logs_days`, then the oldest until the log files are
  under the cap). The file being written (the newest date in its name) is never deleted; if it
  alone is over the cap, every other log file goes. `pooltime doctor`'s storage line shows the
  logs against the cap.
- `retention.logs_days = 0` and `retention.logs_max_mb = 0` now mean "no limit" (no age limit,
  no size cap), like `journal_max_requests = 0`. Before, 0 deleted every log file but the
  current one.
- A host that does not resolve (this machine's DNS is down, or a DNS filter blocks it) no longer
  counts against your accounts. Before, every request tried each account in turn, failed each
  with `transport:dns`, recorded it as that account's error, and DNS failures of token refreshes
  could mark accounts `erroring`. Now:
  - Nothing is recorded against the account: its status and health are unchanged, the journal
    shows `network:dns` (API host) or `refresh:network:dns` (token host), and `doctor` leaves
    these out of the accounts' error rates.
  - When a provider's API host does not resolve, its other accounts are skipped (they send to the
    same host), and so is the provider until its next check: one real lookup at most every 2
    seconds, and never more than 5 seconds of skipping after the last failed lookup, so a
    resolver that is down for a moment (wake from sleep, a Wi-Fi change) costs seconds. Any
    answer clears it at once. A mapped request still goes to the other provider. With nowhere
    left to go, the request gets a retryable 502 `api_error` "pooltime: network unavailable (DNS
    lookup failed)", which Claude Code backs off and retries on.
  - When the token host does not resolve, an account whose token is due for refresh but not yet
    expired keeps using it; one whose token has expired is skipped for this request, and another
    account with a fresh token serves it.
  - The log has one warning per host when its lookups start failing and one when it answers
    again, instead of one per attempt. A host failing for 10 minutes shows in `pooltime doctor`
    (`dns <host>`), the dashboard banner and the status API (`network.dns_down`).
  - Other transport failures (connection reset, refused, TLS, timeouts) still fail over as before.

## 1.2.0 - 2026-11-14

### Changed

- Profile sync no longer loads a connected profile's whole `.claude.json` into memory. It parses
  only the two keys pooltime owns there (`mcpServers` and `additionalModelOptionsCache`) and
  writes every other value back as its exact original bytes, so the idle memory of a pool with a
  connected profile no longer grows with the size of that file, and nothing pooltime does not own
  is ever reformatted. The settings `env` checks read only `env` from `settings.json`.

### Routing explained

- The dashboard's Routing view has a **Next request** panel: pick a model (it starts on your most
  requested Claude model this week) and it says which account the next request goes to and why,
  in one line ("Next request for claude-opus-4-5 goes to personal: highest score (3.75, ahead of
  team-1 at 2.50), 7-day 37% used, resets in 4d 21h."). Below it, one row per account: eligible or
  the reason it is out (signed out, rate-limited until, billing, reserve tier, over the 5-hour
  limit, at its in-flight cap, ...), 5-hour and 7-day used, 7-day reset, expiry share, taper,
  priority, weight and any timed override, pinned sessions, the score with a bar, and a Next
  marker. It refreshes with the page.
- New `GET /api/v1/routing/preview?model=<id>` (management key) behind it, and the MCP tool
  `explain_routing`. The preview runs the router's own code (the scorer now exposes its
  per-account breakdown as `routing::rank`, which `choose` decides on) and changes nothing: no
  tie-break turn is used, no session is pinned, nothing is journaled.
- The Routing view's help for **Minimum headroom** now says 5-hour headroom (it said 7-day; the
  setting has always applied to the 5-hour window).

### Fixed

- Linux: `pooltime service restart` and `systemctl --user reload pooltime` no longer need
  `/bin/kill` (missing on NixOS): the unit's `ExecReload` runs pooltime itself
  (hidden `<bin> service signal-reload $MAINPID`). A unit written by 1.1.x is updated in place on
  the next `service restart`, without restarting the service (a hand-edited, symlinked or
  read-only unit is left as it is, with a warning, and the reload still goes ahead). CI now runs
  install, restart under load and uninstall against a real systemd user manager.
- A seamless restart no longer waits for blocking work a request started (a profile sync from
  `connect`, a model refresh): the old generation waits only for its own background tasks' work.
- A seamless restart can no longer leave stale account state behind: if the old generation's
  release runs out of time while its database queue is still flushing, the account-state rows
  still queued are dropped instead of landing after the new generation has loaded its state.

## 1.1.1 - 2026-11-13

### Fixed

- Claude Code's connectivity probe (`HEAD /api/hello`) gets an empty 200 instead of a 404, so it
  no longer adds "unknown endpoint" lines to the log and error rows to the request journal.

## 1.1.0 - 2026-11-13

### Changed

- Usage is shown as **used**, not left, everywhere a person reads it, matching the usage page on
  claude.ai ("40% used"). Dashboard bars fill from 0 to 100% as usage grows (blue, amber from 60%,
  red from 85%); the Overview table reads "5-hour used" and "7-day used", the pool picture reads
  "1.79 of 7 subscriptions used this week", and the Sort menu offers "7-day used" and "5-hour used"
  (a sort saved as "7-day left" or "5-hour left" keeps its order). `pooltime status` and
  `accounts list` show `7D USED` and `pool 2/3 ready · 7d 77% used`; the Claude Code status line
  segment reads `pool 3/4 · 7d 35% used`. The JSON API only gains fields: `seven_day_used` per
  account and `pool.seven_day_used_total` (also in the MCP `pool_usage` answer); `seven_day_left`
  and `seven_day_left_total` are unchanged, and routing is untouched.

### Seamless restarts

- `pooltime service restart` no longer makes new requests wait while the old daemon finishes its
  streams (it used to answer them with 503 for as long as the longest reply took). The service
  now runs `pooltime serve --supervise`: a small supervisor that owns the port and runs the
  daemon as worker processes. A restart starts a new worker from the installed binary (so
  `brew upgrade pooltime && pooltime service restart` picks up the new version), lets it take new
  connections within about a second, and lets the old worker finish its in-flight requests and
  exit. A crashed worker is replaced at once while clients wait on the open port. `service
  status` and `doctor` show the supervisor and its worker generations. See
  [`docs/specs/2026-11-13-seamless-restart.md`](docs/specs/2026-11-13-seamless-restart.md).
- **Once after upgrading:** run `pooltime service install` (or just `pooltime service restart`,
  which notices the old service definition and reinstalls it for you). That one restart still
  waits for in-flight requests (it shows progress, and a Ctrl-C does not leave the service
  unloaded); every later one hands over without a pause. `doctor` warns until it is done.
- One stop signal stops the pool gracefully even when it reaches every pooltime process at once
  (`pkill pooltime`, a service manager signalling the process group): in-flight streams finish.
- Only one daemon process at a time runs the background work and writes account state; the
  new one picks up what the old one learned (rate limits, expired logins, billing blocks).
- `/health` also reports the answering process's `pid`.

### Fixed

- `POST /v1/messages/count_tokens` (Claude Code's token counting) no longer fails with
  "unknown endpoint". Claude models are counted by Anthropic through a pooled account, with the
  same credential handling and proxy-key enforcement as `/v1/messages`; it never pins a session,
  counts as a served request or touches usage and burn analytics. Models Codex serves get a local
  estimate (request bytes / 4, flagged `x-pool-estimate: 1`) because OpenAI has no such endpoint.
  The request shows in the journal without attempts.

## 1.0.1 - 2026-11-12

### Dashboard

- Accounts are listed soonest 7-day reset first by default, with a remembered sort menu
  (7-day reset, 7-day left, 5-hour left, state, name, activity), search and state/provider
  filters.
- The account summary now shows everything bro's did: 5-hour and 7-day resets as columns
  (passed resets rolled forward and marked estimated), plan and rate tier, last used, usage
  freshness and errors, access-token expiry, request and token counts, and sessions in flight.
  "Accounts by severity" became "Needs attention". See
  [`docs/dashboard-parity.md`](docs/dashboard-parity.md).
- A favicon.

### Sign-in

- Pasting Claude's 6-digit email verification code into pooltime now explains where it goes
  (the Claude sign-in tab) instead of reporting a malformed code.

### Build

- Smaller, faster dev and test builds: trimmed debug info and a single integration-test binary.

## 1.0.0 - 2026-11-08

First stable release. pooltime replaces the pool in bro-cli.

### Pool and proxy (M1)

- One local Anthropic-compatible endpoint (`127.0.0.1:3460`) in front of several Claude Max/Pro
  and ChatGPT (Codex) accounts. Anthropic SSE is forwarded byte for byte; Codex Responses streams
  are translated to Anthropic messages, including thinking blocks and tool calls.
- Routing by 5-hour and 7-day headroom with sticky sessions, priorities and weights, failover on
  quota 429s, overload retries with backoff, and Claude-family to Codex model mappings.
- Token refresh, usage polling, billing and access-denied detection, and cooldowns until reset.
- Browser and paste sign-in for Claude and ChatGPT accounts, or reuse of a Codex CLI sign-in.
- `pooltime connect` points Claude Code profiles at the pool and pins the newest models;
  `disconnect` restores them. Profiles stay in sync while the pool runs.
- `pooltime import bro`, `pooltime setup`, a launchd / systemd `--user` service, and a local web
  dashboard with a management API.
- Static musl builds for Linux, Homebrew tap and an install script.

### Follow-ups (F1-F8)

- Account health states: `expiring` and `erroring`, expiry countdowns, proactive needs-login
  checks, and batch re-login (`pooltime accounts relogin --expiring | --dead | --all`).
- A status line segment composed with the profile's own status line (`connect --statusline`).
- Desktop notifications for expiring and dead accounts (macOS, Linux `notify-send`).
- A request journal with attempt chains (`pooltime logs --request`), the Requests and Events
  views, time-boxed debug mode, and retention.
- Weekly "subscriptions burned" analytics with a forecast and idle-account list.
- An MCP server for Claude Code (`connect --mcp`): usage, health, re-login links, weights,
  recent errors and request explanations.
- A full `pooltime doctor`.
- Documentation for users and coding agents (`README.md`, `docs/`, `AGENTS.md`, `llms.txt`).

### Performance

On the same machine as bro, against fake upstreams: about 40% of bro's idle memory in a fresh
daemon (the gap narrows with a large connected `.claude.json`) and 1.5–2.7× faster cold starts. See [`docs/perf.md`](docs/perf.md).
