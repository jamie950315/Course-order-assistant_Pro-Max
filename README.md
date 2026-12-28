# 台灣科技大學 選課志願序小幫手

為了選到想要的課，你還在一門一門手動丟到課程查詢嗎？\
正在猶豫搶手的課程應該怎麼排比較好？

恭喜你，你找到好東西了\
這個小程式能自動分析你的選課清單\
並自動查詢選課人數與限制\
替你計算選課比例\
只需一鍵就能了解所有欲選課程的選課狀況

現在就下載體驗吧

> 有任何問題歡迎在 [Issues](https://github.com/NTUST-Tool/Course-order-assistant/issues) 提出（本分支未開啟 Issues），我有看到就會盡量回覆
>
> 本分支修改自上游專案 [NTUST-Tool/Course-order-assistant](https://github.com/NTUST-Tool/Course-order-assistant)。

### 下載連結：

| Windows | Linux | macOS Apple Silicon |
|:---:|:---:|:---:|
| [下載](https://github.com/jamie950315/Course-order-assistant_Pro-Max/releases/latest/download/Course-order-assistant.exe) | [下載](https://github.com/jamie950315/Course-order-assistant_Pro-Max/releases/latest/download/Course-order-assistant-linux.zip) | [下載](https://github.com/jamie950315/Course-order-assistant_Pro-Max/releases/latest/download/Course-order-assistant-macos-arm64.zip) |

其他平台與各版本提供的檔案，請查看[本分支發布頁](https://github.com/jamie950315/Course-order-assistant_Pro-Max/releases/latest)，以該頁實際附件為準。最新發布版之後才加入的功能需自行編譯，請參考[從原始碼執行](docs/monitoring.md#從原始碼執行)。

## 使用教學

以下為選課分析流程；課程監測請見[監測功能指南](docs/monitoring.md)。原有截圖為分析功能示意，啟動後請先在主選單選擇功能 `1`。

0. (非windows使用者) 解壓縮檔案
1. 打開選課清單

   ![image](https://github.com/NTUST-Tool/Course-order-assistant/assets/54392299/06ee9b2e-0bc5-46c4-a886-e62bfff529e1)

2. 按下ctrl+S，存檔類型建議選擇純 HTML

   ![image](https://github.com/NTUST-Tool/Course-order-assistant/assets/54392299/a48d1e87-0bbf-4ea0-a62a-a5e6aabbda7c)

3. 以下方式擇一啟動，再於主選單選擇功能 `1`：

   * a. 拖曳網頁存檔至Course-order-assistant.exe

     ![image](https://github.com/user-attachments/assets/a34b1f90-c540-4625-a19c-8d865f852d60)

   * b. 打開cmd，輸入 `Course-order-assistant.exe "XXX.html"`

     ![image](https://github.com/user-attachments/assets/ef413483-51b6-4120-bac5-4d2a1c16f488)

   * c. 不指定檔案直接啟動時，選擇功能 `1`，再輸入 HTML 檔案路徑。完成分析後，按 Enter 返回主選單；選擇 `0` 結束程式。

   支援「初選登記選課頁面」（含志願順序與預先設定課程）及一般「選課清單」頁面。可用 `--phase pre`（初選人數上限）或 `--phase adddrop`（加退選／新生第一學期初選人數上限）直接指定階段並略過詢問；未指定時，初選登記選課頁面預設使用初選，其餘頁面會詢問且按 Enter 預設為初選。

   讀取到志願序時，分析結果會依志願排序顯示：
   * 無上限的課程會顯示為「不限」，分析時視為必上。
   * 初選階段會額外並排顯示「分散(%)」、「依類型(%)」、「搶課(%)」三種假設情境的實際選上機率與「把握」（有把握／不確定／機會低），並保留「比例機率(%)」（忽略志願序，等同第 1 志願最壞情況）。三種情境皆為假設（非統計資料，因對手志願序不公開）：分散假設各類課程皆落在第 1–6 志願；依類型假設語言／通識較前（1–3）、系上課程較後（3–8）、國防與體育為 1–6；搶課假設語言／通識為 1–2、國防為 1–3、系上與體育為 1–6。模擬已計入個人衝堂、學分／通識／體育上限與「前一志願中選則扣 50 分」規則，未計入對手的衝堂與退選。
   * 另會列出可能略過的志願與原因、衝堂課程與共同節次、各情境平均學分與最大可修學分（僅在讀到四技一至三年級身分時提醒 16–25 學分範圍，實際規定以學校為準）。
   * 若初選至少有 2 個志願，程式會詢問「最想上的課」與「至少要上其中一門的課」（亦可用 `--want CODE` 與 `--need CODE,CODE` 指定），並比較單步調整後的志願順序、顯示取捨代價；建議僅供參考，不會修改學校系統資料。

4. 根據查詢結果自行調整志願序

   ![image](https://github.com/user-attachments/assets/c5e72fe5-14e2-49a7-b876-14a718a6573b)

> 非官方開發，結果僅供參考，開發者 **不負** 任何責任

## 課程監測與通知

在主選單選擇功能 `2`，可定期查詢指定課程的人數；發現空缺時，會在本機提醒並透過 ntfy.sh 發送通知。支援多個課程代碼、自訂查詢間隔，以及輸入 `Q` 再按 Enter 返回主選單。

第一次使用需在 ntfy app 訂閱程式顯示的隨機頻道。頻道名稱不包含學號，但不是加密或身分驗證，請勿公開。程式只提供查詢與提醒，不會自動選課，也不保證能選上。

完整步驟、通知規則、隱私限制與疑難排解，請見[監測功能指南](docs/monitoring.md)。

---
## FAQ

1. 若windows無法執行，並顯示以下畫面，請安裝[ Visual C++ 可轉散發套件](https://aka.ms/vs/17/release/vc_redist.x64.exe)

> ![image](https://github.com/NTUST-Tool/Course-order-assistant/assets/54392299/38e3993f-21f2-4d23-bb7b-dfee35d1e9d8)

2. Windows 已保護您的電腦

> 按照以下步驟即可正常執行
>
> ![image](https://github.com/user-attachments/assets/42cbe323-0081-4ae4-b115-57734a4fb6f8)
>
> ![image](https://github.com/user-attachments/assets/18d82ef8-04a5-410d-aabc-8014d50a942a)

## Star History

[![Star History Chart](https://api.star-history.com/svg?repos=NTUST-Tool/Course-order-assistant&type=Date)](https://www.star-history.com/#NTUST-Tool/Course-order-assistant&Date)
