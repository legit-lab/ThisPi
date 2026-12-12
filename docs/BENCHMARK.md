# ThisPi Windows benchmark

Kurulu ThisPi Native 0.12.45 ikilisinde üç eşzamanlı `explore` görevi, iki delegasyon yolunda da aynı istemler ve aynı dört eklentiyle çalıştırıldı. Windows 11 Pro 26200 ve Ryzen 7 5800X3D üzerinde her yol için bir ısınma ve dokuz ölçüm alındı. Süreler ve bellek değerleri medyandır.

| Ölçüm | Ayrı süreçli `subagent` | Süreç içi `subagent_session` |
| --- | ---: | ---: |
| Ana oturum açılışı | 77,4 ms | 75,6 ms |
| Üçüncü alt ajan isteğine kadar | 142,2 ms | 7,4 ms |
| Delegasyon sonucuna kadar | 442,4 ms | 159,1 ms |
| Eşzamanlı çalışmada tepe süreç sayısı | 20 | 5 |
| Eşzamanlı çalışmada tepe özel bellek | 89,2 MiB | 23,6 MiB |

Ayrı süreçli yolda **4 `pi.exe`, 12 `pi-rust-ext.exe`, 4 `hello.exe`** görüldü. Süreç içi yolda **1 `pi.exe`, 3 `pi-rust-ext.exe`, 1 `hello.exe`** görüldü. Böylece süreç sayısı %75, özel bellek yaklaşık %74 azaldı. Her iki yolda da oturum kapanınca gözlenen süreçlerin tamamı çıktı.

Süreler ana oturumun RPC açılışı için süreç başlatıldığında, delegasyon için istem gönderildiğinde başlatıldı. Üç model isteği aynı anda gözlenebilsin diye yerel model taklidi, üçüncü istekten sonra iki yola da aynı 150 ms beklemeyi ekledi. Bu bekleme sonuç süresine dahil. Bellek, bu aralıkta süreç ağacının Windows özel bellek toplamının örneklenen en yüksek değeri. Ölçüm yerel delegasyon maliyetini gösterir. Canlı model, Web Search, MCP ve kabuk iş yükleri ölçülmedi.
