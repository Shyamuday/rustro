# Kotak Neo credentials

Follow the [direct Kotak login setup](README.md#direct-kotak-login). Create the access token in Neo and enroll your own authenticator. Pass the resulting Base32 seed as KOTAK_TOTP_SECRET. The bot generates a fresh code for each login attempt.

Use the read-only kotak_check binary to verify login and market-data access before running the bot.
