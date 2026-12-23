# アニメ配信カレンダー

[しょぼいカレンダー](https://cal.syoboi.jp/)から配信予定を取得し、見たい作品のカレンダー表示と1話ごとの視聴記録ができる、セルフホスト型の Web アプリです。数人の仲間内で使う想定です。

- 配信媒体を選んで作品を登録
- 月・週・リストのカレンダー
- 配信開始前のプッシュ通知
- 取得した日時の手動修正 (再取得しても上書きされません)
- 招待制のユーザー登録と2段階認証

## 必要なもの

- Linux (Debian 13 で確認)、メモリ 2GB、空きディスク 5GB
- Docker と Docker Compose v2.24 以上
- HTTPS で公開する手段 (以下では Tailscale を使います)

## セットアップ

```bash
git clone https://github.com/106aleph/ani-cal.git && cd ani-cal
cp .env.example .env
```

`.env` の `SYOBOI_UA_URL` に、自分の連絡先を載せた公開ページの URL を書きます。しょぼいカレンダーへのアクセス時に名乗るためのもので、このリポジトリの URL は使わないでください。

```bash
docker compose up -d --build
docker compose logs | grep セットアップコード
```

サーバー上のブラウザで `http://127.0.0.1:8000/` を開き、セットアップコードを入力して管理者を登録します。コードの有効期限は60分で、切れたら再起動すると新しく発行されます。

別の PC から登録するときは、SSH で転送して同じ URL を開きます。

```bash
ssh -L 8000:127.0.0.1:8000 <サーバー>
```

登録できたら、Tailscale で公開します。

```bash
sudo tailscale serve --bg 8000
```

`https://<ホスト名>.<tailnet名>.ts.net/` で開けます。初回は番組データの取得に数分かかります。

ほかのユーザーは、「管理」タブで発行した招待コードで登録します。

## 通知

画面右上の「通知」から有効にします。iPhone と iPad では、先にホーム画面へ追加してください (iOS 16.4 以降)。ログアウトすると、その端末への通知は止まります。

## 更新とバックアップ

バックアップには `sqlite3` が必要です。パスワードのハッシュや鍵を含むので、他人が読めない場所に置いてください。

```bash
# バックアップ
(umask 077; sudo sqlite3 data/anime.db ".backup $HOME/backup-$(date +%F).db")

# 更新
git pull && docker compose up -d --build
```

## ログインできなくなったとき

```bash
docker compose exec -u app app ani-cal user reset-password <ユーザー名>  # 仮パスワードを表示
docker compose exec -u app app ani-cal user reset-2fa <ユーザー名>       # 2段階認証を解除
docker compose exec -u app app ani-cal turnstile off                     # Turnstile を無効化
```

## 公開するときのセキュリティ

tailnet の外に公開する場合の設定です。

- アプリのポートは直接公開せず、Cloudflare Tunnel や Caddy など、HTTPS を終端するプロキシの後ろに置きます。
- 公開する前に管理者を登録します。
- `.env` で `ALLOWED_HOSTS` に使うホスト名をすべて書き、`REQUIRE_2FA=all` にします。
- プロキシは、`X-Forwarded-For` の末尾に接続元を追記するものを使います。別のホストで動かすなら、そのアドレスを `TRUSTED_PROXIES` に書き、`COOKIE_SECURE=1` も設定します。
- 接続数とタイムアウトは、プロキシでも制限します。
- 公開後にログインし、`docker compose logs | grep auth` の `ip=` が実際の接続元になっているか確認します。

bot 対策に Cloudflare Turnstile も使えます。`ALLOWED_HOSTS` を設定してから、「管理」タブで有効にしてください。

## 取得の頻度

[しょぼいカレンダーの bot 向けルール](https://docs.cal.syoboi.jp/rule/bot/)に沿って、1.5秒以上の間隔を空け、6時間ごとに差分だけを取得します。間隔や対象は `.env` で変えられます。項目は `.env.example` を見てください。

## 開発

```bash
cd app
DB_PATH=./dev.db BIND=127.0.0.1:8000 cargo run
cargo test
cargo build && bash tests/regression.sh target/debug/ani-cal
```

## 連絡先

しょぼいカレンダーへのアクセスに問題があれば、[Misskey](https://misskey.106aleph.xyz/@106aleph) へお願いします。脆弱性の報告方法は [SECURITY.md](SECURITY.md) にあります。個人用のアプリなので、サポートは保証しません。

## ライセンス

[MIT](LICENSE)
