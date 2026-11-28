using System;
using System.Collections.Generic;
using System.IO;
using System.Reflection;
using System.Threading.Tasks;
using Microsoft.UI.Input;
using Microsoft.UI.System;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Windows.Graphics;
using Windows.Storage.Pickers;
using Windows.System;
using Windows.UI.Core;
using WinRT.Interop;
using InkStone.App.Controls;
using InkStone.App.Diagnostics;
using InkStone.App.Models;
using InkStone.App.Native;
using InkStone.App.Views;

namespace InkStone.App;

public sealed partial class MainWindow : Window
{
    public StudioViewModel ViewModel { get; }
    private readonly ThemeSettings _themeSettings;
    private bool _isFullscreen;
    private ReferenceImageWindow? _referenceImage;

    public MainWindow(StudioViewModel viewModel, bool runDemoStrokes = false)
    {
        InitializeComponent();
        ViewModel = viewModel;
        var vaultDialogs = new GalleryVaultDialogs(this, new GalleryVault());
        ViewModel.EnsureGalleryVaultAsync = hasLocked => vaultDialogs.EnsureConfiguredAsync(hasLocked);
        ViewModel.VerifyGalleryVaultAsync = reason => vaultDialogs.UnlockAsync(reason);
        ViewModel.ConfigureGalleryVaultAsync = hasLocked => vaultDialogs.ManageAsync(hasLocked);

        Title = "砚绘 InkStone";
        SystemBackdrop = new MicaBackdrop();
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(AppTitleBar);
        SwapChainPanelInterop.ApplyAppIcon(AppWindow);

        // DPI-aware initial window size matching macOS (1376 x 910 DIPs clamped to display work area)
        double scale = SwapChainPanelInterop.GetWindowDpiScale(this);
        var displayArea = DisplayArea.GetFromWindowId(AppWindow.Id, DisplayAreaFallback.Primary);
        int maxW = Math.Max(900, displayArea.WorkArea.Width - 36);
        int maxH = Math.Max(680, displayArea.WorkArea.Height - 48);
        int targetW = Math.Min((int)Math.Round(1376 * scale), maxW);
        int targetH = Math.Min((int)Math.Round(910 * scale), maxH);
        AppWindow.Resize(new SizeInt32(targetW, targetH));

        if (AppWindow.Presenter is OverlappedPresenter presenter)
        {
            presenter.PreferredMinimumWidth = (int)Math.Round(850 * scale);
            presenter.PreferredMinimumHeight = (int)Math.Round(650 * scale);
        }

        // Center window on display work area
        int cx = displayArea.WorkArea.X + Math.Max(0, (displayArea.WorkArea.Width - targetW) / 2);
        int cy = displayArea.WorkArea.Y + Math.Max(0, (displayArea.WorkArea.Height - targetH) / 2);
        AppWindow.Move(new PointInt32(cx, cy));

        var (screenW, screenH) = SwapChainPanelInterop.GetPrimaryDisplayPixels(this);
        ViewModel.RefreshTemplates(screenW, screenH);

        Studio.Initialize(ViewModel, this);
        Studio.ReferenceImageRequested += ShowReferenceImage;
        Gallery.ViewModel = ViewModel;

        _themeSettings = ThemeSettings.CreateForWindowId(AppWindow.Id);
        _themeSettings.Changed += OnSystemThemeChanged;
        WindowRootGrid.ActualThemeChanged += (_, _) => ApplyTitleBarCaptionColors();
        if (AppWindowTitleBar.IsCustomizationSupported())
        {
            AppWindow.TitleBar.PreferredHeightOption = TitleBarHeightOption.Tall;
        }
        ApplyTitleBarCaptionColors();

        ViewModel.StateSynced += SyncChrome;
        ViewModel.PropertyChanged += OnViewModelPropertyChanged;
        ViewModel.ShowNewCanvasDialogRequested += () => _ = ShowNewCanvasDialogAsync(editMode: false);
        ViewModel.ShowCanvasPropertiesDialogRequested += () => _ = ShowNewCanvasDialogAsync(editMode: true);
        ViewModel.ShowExportDialogRequested += () => _ = ShowExportDialogAsync();
        ViewModel.ShowOpenFileDialogRequested += () => _ = ShowOpenFilePickerAsync();
        ViewModel.ShowSaveAsDialogRequested += () => _ = ShowSaveAsPickerAsync();
        ViewModel.ShowRefineSelectionDialogRequested += () => _ = ShowRefineSelectionDialogAsync();
        ViewModel.ShowShortcutsDialogRequested += () => _ = ShowShortcutsDialogAsync();
        ViewModel.FocusGallerySearchRequested += () => Gallery.FocusSearch();

        Activated += (_, args) =>
        {
            bool active = args.WindowActivationState != WindowActivationState.Deactivated;
            DebugLog.Trace("window", $"激活状态={args.WindowActivationState}");
            Studio.CanvasControl.SetWindowActive(active);
            if (active && ViewModel.IsGalleryVisible && !ViewModel.GalleryOperationPending)
            {
                ViewModel.RefreshGallery();
                Gallery.RefreshUI();
            }
        };

        AppWindow.Closing += (_, args) => args.Cancel = !ViewModel.SaveDocumentSilent();
        Closed += (_, _) =>
        {
            DebugLog.Marker("主窗口关闭");
            _referenceImage?.Close();
            _themeSettings.Changed -= OnSystemThemeChanged;
            Studio.CloseAllFloatingPanels();
            ViewModel.Dispose();
        };

        DebugLog.Marker("主窗口创建");
        DebugLog.WriteGpuInfo(ViewModel.Session.GetGpuInfoJson());
        SyncChrome();

        if (runDemoStrokes)
        {
            WindowRootGrid.Loaded += (_, _) =>
            {
                DispatcherQueue.TryEnqueue(() =>
                {
                    ViewModel.RunDemoBrushProof();
                    SyncChrome();
                });
            };
        }
    }

    private void OnViewModelPropertyChanged(object? sender, System.ComponentModel.PropertyChangedEventArgs e)
    {
        if (e.PropertyName == nameof(StudioViewModel.IsGalleryVisible) && ViewModel.IsGalleryVisible)
        {
            _referenceImage?.Close();
            Studio.CloseAllFloatingPanels();
            Gallery.RefreshUI();
        }
        if (e.PropertyName is nameof(StudioViewModel.IsGalleryVisible)
            or nameof(StudioViewModel.DocumentTitle)
            or nameof(StudioViewModel.IsDocumentDirty)
            or nameof(StudioViewModel.IsInspectorVisible))
        {
            SyncChrome();
        }
    }

    private void SyncChrome()
    {
        bool inGallery = ViewModel.IsGalleryVisible;
        Title = inGallery ? "作品库 — 砚绘 InkStone" : $"{ViewModel.WindowTitleText} — 砚绘 InkStone";
        TitleDocName.Text = ViewModel.DocumentTitle;
        TitleDocSubtitle.Text = ViewModel.DocumentSubtitle;
        DirtyDot.Visibility = ViewModel.IsDocumentDirty ? Visibility.Visible : Visibility.Collapsed;

        UndoButton.IsEnabled = ViewModel.CanUndo || ViewModel.HasFloatingTransform;
        RedoButton.IsEnabled = ViewModel.CanRedo;
        ToolTipService.SetToolTip(UndoButton, ViewModel.UndoTooltip);
        ToolTipService.SetToolTip(RedoButton, ViewModel.RedoTooltip);

        InspectorToggleButton.IsChecked = ViewModel.IsInspectorVisible;

        Visibility studioVis = inGallery ? Visibility.Collapsed : Visibility.Visible;
        Visibility galleryVis = inGallery ? Visibility.Visible : Visibility.Collapsed;

        BackToStudioButton.Visibility = galleryVis;
        GalleryBrandTitle.Visibility = galleryVis;
        GalleryToggleButton.Visibility = studioVis;
        StudioTitleGroup.Visibility = studioVis;
        StudioCommandBar.Visibility = studioVis;

        Gallery.Visibility = galleryVis;
        Studio.Visibility = studioVis;
    }

    private void OnSystemThemeChanged(ThemeSettings sender, object args) =>
        DispatcherQueue.TryEnqueue(() =>
        {
            ApplyTitleBarCaptionColors();
            Studio.RefreshToolRailBrushes();
            Gallery.RefreshContentOnly();
        });

    private void ApplyTitleBarCaptionColors() =>
        ApplyCaptionColors(AppWindow.TitleBar, WindowRootGrid.ActualTheme, _themeSettings.HighContrast);

    internal static void ApplyCaptionColors(AppWindowTitleBar tb, ElementTheme theme, bool useSystemColors)
    {
        if (!AppWindowTitleBar.IsCustomizationSupported()) return;

        bool isDark = theme == ElementTheme.Dark;
        tb.ButtonBackgroundColor = useSystemColors ? null : Microsoft.UI.Colors.Transparent;
        tb.ButtonInactiveBackgroundColor = tb.ButtonBackgroundColor;
        tb.ButtonForegroundColor = useSystemColors ? null : isDark ? Microsoft.UI.Colors.White : Microsoft.UI.Colors.Black;
        tb.ButtonHoverForegroundColor = tb.ButtonForegroundColor;
        tb.ButtonPressedForegroundColor = tb.ButtonForegroundColor;
        tb.ButtonInactiveForegroundColor = useSystemColors ? null : isDark
            ? Windows.UI.Color.FromArgb(160, 255, 255, 255)
            : Windows.UI.Color.FromArgb(140, 0, 0, 0);
        tb.ButtonHoverBackgroundColor = useSystemColors ? null : isDark
            ? Windows.UI.Color.FromArgb(24, 255, 255, 255)
            : Windows.UI.Color.FromArgb(16, 0, 0, 0);
        tb.ButtonPressedBackgroundColor = useSystemColors ? null : isDark
            ? Windows.UI.Color.FromArgb(40, 255, 255, 255)
            : Windows.UI.Color.FromArgb(28, 0, 0, 0);
    }

    // ── Complete Windows Keyboard Shortcuts (matching macOS 1:1 with Ctrl/Alt) ──
    private static bool IsKeyDown(VirtualKey key) =>
        InputKeyboardSource.GetKeyStateForCurrentThread(key).HasFlag(CoreVirtualKeyStates.Down);

    private bool IsTextInputFocused()
    {
        object? focused = FocusManager.GetFocusedElement(WindowRootGrid.XamlRoot);
        return focused is TextBox or PasswordBox or RichEditBox or AutoSuggestBox or NumberBox;
    }

    private void WindowRootGrid_PreviewKeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (ViewModel.GalleryOperationPending ||
            VisualTreeHelper.GetOpenPopupsForXamlRoot(WindowRootGrid.XamlRoot).Any(p => p.Child is ContentDialog)) return;
        bool ctrl = IsKeyDown(VirtualKey.Control);
        bool alt = IsKeyDown(VirtualKey.Menu);
        bool shift = IsKeyDown(VirtualKey.Shift);

        if (e.Key == VirtualKey.F11)
        {
            ToggleFullscreen();
            e.Handled = true;
            return;
        }

        if (ViewModel.IsGalleryVisible)
        {
            if (ctrl && !alt && e.Key == VirtualKey.F) ViewModel.RequestFocusSearch();
            else if (ctrl && !alt && !shift && e.Key == VirtualKey.O) ViewModel.RequestOpenFileDialog();
            else if (ctrl && !alt && !shift && e.Key == VirtualKey.N) ViewModel.RequestNewCanvasDialog();
            else if ((ctrl && shift && !alt && e.Key == VirtualKey.G) || (!IsTextInputFocused() && e.Key == VirtualKey.Escape))
                _ = ViewModel.ToggleGalleryAsync();
            else return;
            e.Handled = true;
            return;
        }

        // Text controls retain their native editing shortcuts.
        if (ctrl)
        {
            bool editingText = IsTextInputFocused();
            if (editingText && e.Key is VirtualKey.C or VirtualKey.X or VirtualKey.V or VirtualKey.A or VirtualKey.Z)
            {
                return;
            }

            bool handled = HandleControlShortcut(e.Key, shift, alt);
            if (handled) e.Handled = true;
            return;
        }

        // Alt modifier tracking for temporary eyedropper / cursor
        if (e.Key == VirtualKey.Menu)
        {
            Studio.CanvasControl.OnModifierKeyDown(VirtualKey.Menu);
            return;
        }

        if (IsTextInputFocused()) return;

        // Non-Ctrl painting & viewport shortcuts
        if (HandleStudioKey(e.Key, shift, alt))
        {
            e.Handled = true;
        }
    }

    private void WindowRootGrid_KeyUp(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key is VirtualKey.Space or VirtualKey.R or VirtualKey.Menu)
        {
            Studio.CanvasControl.OnModifierKeyUp(e.Key);
        }
    }

    private bool HandleControlShortcut(VirtualKey key, bool shift, bool alt)
    {
        switch (key)
        {
            case VirtualKey.Z:
                if (shift) ViewModel.Redo();
                else ViewModel.Undo();
                return true;
            case VirtualKey.Y:
                ViewModel.Redo();
                return true;
            case VirtualKey.S:
                if (shift) ViewModel.RequestSaveAsDialog();
                else ViewModel.SaveDocument();
                return true;
            case VirtualKey.N:
                if (shift) ViewModel.AddPaintLayer();
                else ViewModel.RequestNewCanvasDialog();
                return true;
            case VirtualKey.O:
                ViewModel.RequestOpenFileDialog();
                return true;
            case VirtualKey.E:
                if (alt && shift) ViewModel.RequestExportDialog();
                else if (shift) ViewModel.MergeVisible();
                else ViewModel.MergeDown();
                return true;
            case VirtualKey.G:
                if (alt) ViewModel.ToggleActiveClip();
                else if (shift) _ = ViewModel.ToggleGalleryAsync();
                else ViewModel.GroupActiveLayer();
                return true;
            case VirtualKey.J:
                ViewModel.DuplicateActiveLayer();
                return true;
            case VirtualKey.T:
                ViewModel.SelectTool(InkTool.Transform);
                return true;
            case VirtualKey.A:
                ViewModel.SelectAll();
                return true;
            case VirtualKey.D:
                ViewModel.ClearSelection();
                return true;
            case VirtualKey.I:
                if (alt) ViewModel.ToggleInspector();
                else if (shift) ViewModel.InvertSelection();
                else return false;
                return true;
            case VirtualKey.B:
                if (alt) ViewModel.RequestShowBrushParameters();
                else if (shift) ViewModel.RequestShowBrushLibrary();
                else return false;
                return true;
            case VirtualKey.X:
                ViewModel.CutToClipboard();
                return true;
            case VirtualKey.C:
                ViewModel.CopyToClipboard();
                return true;
            case VirtualKey.V:
                _ = ViewModel.PasteFromClipboardAsync();
                return true;
            case VirtualKey.F:
                ViewModel.RequestFocusSearch();
                return true;
            case VirtualKey.Number0:
            case VirtualKey.NumberPad0:
                ViewModel.FitToWindow();
                return true;
            case VirtualKey.Number1:
            case VirtualKey.NumberPad1:
                ViewModel.ActualPixels();
                return true;
            case (VirtualKey)187: // '=' / '+'
            case VirtualKey.Add:
                ViewModel.ZoomIn();
                return true;
            case (VirtualKey)189: // '-'
            case VirtualKey.Subtract:
                ViewModel.ZoomOut();
                return true;
            case (VirtualKey)219: // '['
                ViewModel.ShiftActiveLayer(-1);
                return true;
            case (VirtualKey)221: // ']'
                ViewModel.ShiftActiveLayer(1);
                return true;
            default:
                return false;
        }
    }

    private bool HandleStudioKey(VirtualKey key, bool shift, bool alt)
    {
        switch (key)
        {
            case VirtualKey.Space:
                Studio.CanvasControl.OnModifierKeyDown(VirtualKey.Space);
                return true;
            case VirtualKey.R:
                Studio.CanvasControl.OnModifierKeyDown(VirtualKey.R);
                return true;
            case VirtualKey.Escape:
                return Studio.CanvasControl.HandleEscapeKey();
            case VirtualKey.Enter:
                if (ViewModel.HasFloatingTransform)
                {
                    ViewModel.ApplyTransform();
                    return true;
                }
                return false;
            case VirtualKey.Delete:
            case VirtualKey.Back:
                if (alt) ViewModel.FillForeground();
                else ViewModel.ClearPixels();
                return true;

            // Tools
            case VirtualKey.B: ViewModel.SelectTool(InkTool.Brush); return true;
            case VirtualKey.E: ViewModel.SelectTool(InkTool.Eraser); return true;
            case VirtualKey.S: ViewModel.SelectTool(InkTool.Smudge); return true;
            case VirtualKey.K:
                if (shift) ViewModel.ToggleWillowMode();
                else ViewModel.SelectTool(InkTool.Willow);
                return true;
            case VirtualKey.G:
                if (shift) ViewModel.SelectTool(ViewModel.ActiveFillTool == InkTool.Bucket ? InkTool.Gradient : InkTool.Bucket);
                else ViewModel.SelectTool(ViewModel.ActiveFillTool);
                return true;
            case VirtualKey.I: ViewModel.SelectTool(InkTool.Picker); return true;
            case VirtualKey.L: ViewModel.SelectTool(InkTool.Lasso); return true;
            case VirtualKey.W: ViewModel.SelectTool(InkTool.Wand); return true;
            case VirtualKey.V: ViewModel.SelectTool(InkTool.Move); return true;
            case VirtualKey.H: ViewModel.SelectTool(InkTool.Hand); return true;
            case VirtualKey.Z: ViewModel.SelectTool(InkTool.Zoom); return true;

            // Colors
            case VirtualKey.X: ViewModel.SwapColors(); return true;
            case VirtualKey.D: ViewModel.ResetColors(); return true;

            // View orientation
            case VirtualKey.F:
                if (shift) ViewModel.FlipViewVertical();
                else ViewModel.FlipViewHorizontal();
                return true;
            case (VirtualKey)188: // ','
                ViewModel.RotateViewLeft15();
                return true;
            case (VirtualKey)190: // '.'
                ViewModel.RotateViewRight15();
                return true;
            case (VirtualKey)220: // '\'
                ViewModel.ResetViewOrientation();
                return true;

            // Alpha lock '/'
            case (VirtualKey)191:
                ViewModel.ToggleActiveAlphaLock();
                return true;

            // Brush size '[' / ']' and hardness Shift+[ / Shift+]
            case (VirtualKey)219: // '['
                if (shift) ViewModel.AdjustHardnessByDelta(-0.05f);
                else ViewModel.AdjustBrushSizeBySteps(-1);
                return true;
            case (VirtualKey)221: // ']'
                if (shift) ViewModel.AdjustHardnessByDelta(0.05f);
                else ViewModel.AdjustBrushSizeBySteps(1);
                return true;

            // Opacity 1-9 / 0
            case >= VirtualKey.Number0 and <= VirtualKey.Number9:
            {
                int digit = key - VirtualKey.Number0;
                ViewModel.SetActiveToolOpacity(digit == 0 ? 1f : digit / 10f);
                return true;
            }

            // Transform arrow nudge
            case VirtualKey.Left:
            case VirtualKey.Right:
            case VirtualKey.Up:
            case VirtualKey.Down:
                return Studio.CanvasControl.HandleArrowNudge(key, shift);

            default:
                return false;
        }
    }

    // ── Dialogs & File Pickers ───────────────────────────────────────────────
    private async Task ShowNewCanvasDialogAsync(bool editMode)
    {
        var initial = editMode
            ? new CanvasSpec
            {
                Title = ViewModel.DocumentTitle,
                Width = (int)ViewModel.DocumentWidth,
                Height = (int)ViewModel.DocumentHeight,
                Dpi = (int)ViewModel.DocumentDpi,
                ColorSpace = ViewModel.DocumentColorSpace,
                Paper = true,
            }
            : new CanvasSpec();

        var dialog = new NewCanvasDialog(ViewModel, initial, editPropertiesMode: editMode)
        {
            XamlRoot = WindowRootGrid.XamlRoot,
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary)
        {
            if (editMode)
            {
                ViewModel.RenameCurrentDocument(dialog.ResultSpec.Title);
                ViewModel.RaiseNotification("画布属性已更新");
            }
            else
            {
                ViewModel.CreateNewDocument(dialog.ResultSpec);
            }
        }
    }

    private async void MenuPlaceImage_Click(object sender, RoutedEventArgs e)
    {
        try
        {
            var file = await RasterImagePicker.PickAsync(this);
            if (file != null) ViewModel.PlaceImage(file.Path);
        }
        catch (Exception ex)
        {
            ViewModel.RaiseNotification($"无法添加图片：{ex.Message}");
        }
    }

    private async Task ShowOpenFilePickerAsync()
    {
        var picker = new FileOpenPicker();
        InitializeWithWindow.Initialize(picker, SwapChainPanelInterop.GetWindowHandle(this));
        picker.FileTypeFilter.Add(".inkstone");
        picker.FileTypeFilter.Add(".psd");
        RasterImagePicker.AddFileTypes(picker);

        var file = await picker.PickSingleFileAsync();
        if (file != null)
        {
            await ViewModel.ImportExternalFileAsync(file.Path);
        }
    }

    private Task ShowSaveAsPickerAsync() => ShowOutputPickerAsync(true);
    private Task ShowExportDialogAsync() => ShowOutputPickerAsync(false);

    private Task ShowOutputPickerAsync(bool saveAs)
    {
        var id = ViewModel.ActiveProjectId;
        var path = ViewModel.ActiveFilePath;
        return ViewModel.WithOutputPermissionAsync(saveAs ? "另存这幅上锁的作品" : "导出这幅上锁的作品",
            verified => saveAs ? SaveAsAsync(id, path, verified) : ExportAsync(id, path, verified));
    }

    private async Task SaveAsAsync(Guid? id, string? path, bool verified)
    {
        var picker = new FileSavePicker { SuggestedFileName = ViewModel.DocumentTitle };
        InitializeWithWindow.Initialize(picker, SwapChainPanelInterop.GetWindowHandle(this));
        picker.FileTypeChoices.Add("砚绘画稿 (.inkstone)", [".inkstone"]);
        var file = await picker.PickSaveFileAsync();
        if (file != null)
        {
            if (ViewModel.WriteOutput(id, path, verified, file.Path, () => ViewModel.Session.SaveDocument(file.Path) == InkStatus.Ok))
            {
                ViewModel.ActiveProjectId = null;
                ViewModel.ActiveFilePath = file.Path;
                ViewModel.DocumentTitle = file.DisplayName;
                ViewModel.SyncFromEngine();
                ViewModel.RaiseNotification("画稿已保存");
            }
            else
            {
                ViewModel.RaiseNotification("画稿未能保存，请选择其他位置重试。");
            }
        }
    }

    private async Task ExportAsync(Guid? id, string? path, bool verified)
    {
        var formatCombo = new ComboBox
        {
            Header = "导出格式",
            HorizontalAlignment = HorizontalAlignment.Stretch,
            ItemsSource = new[] { "PNG 无损图像 (.png)", "JPEG 图像 (.jpg)", "砚绘画稿 (.inkstone)", "TIFF 图像 (.tiff)", "WebP 图像 (.webp)", "BMP 位图 (.bmp)" },
            SelectedIndex = 0,
        };
        var qualitySlider = new Slider
        {
            Header = "JPEG 质量",
            Minimum = 10,
            Maximum = 100,
            Value = 92,
            Visibility = Visibility.Collapsed,
        };
        formatCombo.SelectionChanged += (_, _) =>
        {
            qualitySlider.Visibility = formatCombo.SelectedIndex == 1 ? Visibility.Visible : Visibility.Collapsed;
        };

        var dialog = new ContentDialog
        {
            XamlRoot = WindowRootGrid.XamlRoot,
            Title = "导出画稿",
            PrimaryButtonText = "选择保存位置…",
            CloseButtonText = "取消",
            DefaultButton = ContentDialogButton.Primary,
            Content = new StackPanel { Spacing = 12, MinWidth = 300, Children = { formatCombo, qualitySlider } },
        };

        if (await dialog.ShowAsync() != ContentDialogResult.Primary) return;

        var (fmt, ext, desc) = formatCombo.SelectedIndex switch
        {
            1 => (InkExportFormat.Jpeg, ".jpg", "JPEG 图像"),
            2 => (InkExportFormat.Inkstone, ".inkstone", "砚绘画稿"),
            3 => (InkExportFormat.Tiff, ".tiff", "TIFF 图像"),
            4 => (InkExportFormat.WebP, ".webp", "WebP 图像"),
            5 => (InkExportFormat.Bmp, ".bmp", "BMP 位图"),
            _ => (InkExportFormat.Png, ".png", "PNG 图像"),
        };

        var picker = new FileSavePicker { SuggestedFileName = ViewModel.DocumentTitle };
        InitializeWithWindow.Initialize(picker, SwapChainPanelInterop.GetWindowHandle(this));
        picker.FileTypeChoices.Add(desc, [ext]);
        var file = await picker.PickSaveFileAsync();
        if (file == null) return;

        float q = (float)(qualitySlider.Value / 100.0);
        string destination = file.Path;
        bool written = await Task.Run(() => ViewModel.WriteOutput(id, path, verified, destination,
            () => ViewModel.Session.ExportDocument(destination, fmt, q) == InkStatus.Ok));
        ViewModel.RaiseNotification(written ? $"已导出 {desc}" : "未能导出作品，请检查保存位置和作品的锁定状态。");
    }

    private async Task ShowRefineSelectionDialogAsync()
    {
        if (!ViewModel.HasSelection)
        {
            ViewModel.RaiseNotification("请先建立选区");
            return;
        }
        var expandBox = new NumberBox { Header = "扩展 / 收缩 (px)", Minimum = -64, Maximum = 64, Value = ViewModel.WandExpand, SpinButtonPlacementMode = NumberBoxSpinButtonPlacementMode.Compact };
        var featherBox = new NumberBox { Header = "羽化半径 (px)", Minimum = 0, Maximum = 64, Value = ViewModel.WandFeather, SpinButtonPlacementMode = NumberBoxSpinButtonPlacementMode.Compact };
        var dialog = new ContentDialog
        {
            XamlRoot = WindowRootGrid.XamlRoot,
            Title = "羽化 / 扩展选区",
            PrimaryButtonText = "应用",
            CloseButtonText = "取消",
            DefaultButton = ContentDialogButton.Primary,
            Content = new StackPanel { Spacing = 12, Children = { expandBox, featherBox } },
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary)
        {
            ViewModel.WandExpand = (int)Math.Clamp(expandBox.Value, -64, 64);
            ViewModel.WandFeather = (float)Math.Clamp(featherBox.Value, 0, 64);
            ViewModel.RaiseNotification("选区羽化与扩展参数已更新");
        }
    }

    private async Task ShowShortcutsDialogAsync()
    {
        var text =
            "B 画笔    E 橡皮    S 涂抹    K 柳叶笔 (Shift+K 铺色/擦除)\n" +
            "G 油漆桶/渐变 (Shift+G 切换)    I 吸管    L 套索    W 魔棒\n" +
            "V 移动    Ctrl+T 自由变换    H 抓手    Z 缩放\n" +
            "[ / ] 笔尖大小    Shift+[ / ] 硬度    1–9 / 0 不透明度\n" +
            "按住 Alt 临时吸管    X 交换颜色    D 默认黑白\n" +
            "空格+拖动 平移    按住 R+拖动 旋转画布    F / Shift+F 翻转视图\n" +
            "精准触摸板：双指滑动平移，捏合缩放，双指转动旋转\n" +
            ", / . 旋转 ±15°    \\ 重置视角    Ctrl+0 适合窗口    Ctrl+1 100%\n" +
            "Ctrl+Z 撤销    Ctrl+Shift+Z 重做    Ctrl+S 保存\n" +
            "Ctrl+Shift+N 新建图层    Ctrl+J 复制图层    Ctrl+G 建立组\n" +
            "Ctrl+E 向下合并    Ctrl+Shift+E 合并可见    Ctrl+Alt+G 剪切蒙版    / 锁定透明\n" +
            "Ctrl+Alt+I 切换检查器    Ctrl+Shift+B 笔刷库    Ctrl+Alt+B 笔刷参数\n" +
            "Delete 清除像素    Alt+Delete 填充前景色    Enter 应用变换    Esc 取消";

        var dialog = new ContentDialog
        {
            XamlRoot = WindowRootGrid.XamlRoot,
            Title = "画室快捷键",
            CloseButtonText = "关闭",
            Content = new TextBlock { Text = text, TextWrapping = TextWrapping.Wrap, LineHeight = 22 },
        };
        await dialog.ShowAsync();
    }

    private void ToggleFullscreen()
    {
        _isFullscreen = !_isFullscreen;
        AppWindow.SetPresenter(_isFullscreen ? AppWindowPresenterKind.FullScreen : AppWindowPresenterKind.Overlapped);
    }

    // ── TitleBar & Menu Handlers ─────────────────────────────────────────────
    private async void GalleryToggle_Click(object sender, RoutedEventArgs e) => await ViewModel.ToggleGalleryAsync();
    private void Undo_Click(object sender, RoutedEventArgs e) => ViewModel.Undo();
    private void Redo_Click(object sender, RoutedEventArgs e) => ViewModel.Redo();
    private void Save_Click(object sender, RoutedEventArgs e) => ViewModel.SaveDocument();
    private void Export_Click(object sender, RoutedEventArgs e) => ViewModel.RequestExportDialog();
    private void InspectorToggle_Click(object sender, RoutedEventArgs e) => ViewModel.ToggleInspector();

    private void RenameFlyout_Opening(object? sender, object e)
    {
        RenameTitleBox.Text = ViewModel.DocumentTitle;
        RenameTitleBox.SelectAll();
    }

    private void RenameTitleBox_KeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key == VirtualKey.Enter)
        {
            ConfirmRename_Click(sender, e);
            e.Handled = true;
        }
    }

    private void ConfirmRename_Click(object sender, RoutedEventArgs e)
    {
        ViewModel.RenameCurrentDocument(RenameTitleBox.Text);
        RenameFlyout.Hide();
    }

    private void MenuNewCanvas_Click(object sender, RoutedEventArgs e) => ViewModel.RequestNewCanvasDialog();
    private void MenuOpenImport_Click(object sender, RoutedEventArgs e) => ViewModel.RequestOpenFileDialog();
    private void MenuCanvasProperties_Click(object sender, RoutedEventArgs e) => ViewModel.RequestCanvasPropertiesDialog();
    private void MenuSaveAs_Click(object sender, RoutedEventArgs e) => ViewModel.RequestSaveAsDialog();
    private void MenuExit_Click(object sender, RoutedEventArgs e) => Close();

    private void MenuCut_Click(object sender, RoutedEventArgs e) => ViewModel.CutToClipboard();
    private void MenuCopy_Click(object sender, RoutedEventArgs e) => ViewModel.CopyToClipboard();
    private void MenuPaste_Click(object sender, RoutedEventArgs e) => _ = ViewModel.PasteFromClipboardAsync();
    private void MenuSearch_Click(object sender, RoutedEventArgs e) => ViewModel.RequestFocusSearch();
    private void MenuFillFg_Click(object sender, RoutedEventArgs e) => ViewModel.FillForeground();
    private void MenuFillBg_Click(object sender, RoutedEventArgs e) => ViewModel.FillBackground();
    private void MenuClearPixels_Click(object sender, RoutedEventArgs e) => ViewModel.ClearPixels();
    private void MenuTransform_Click(object sender, RoutedEventArgs e) => ViewModel.SelectTool(InkTool.Transform);
    private void MenuTransformFlipH_Click(object sender, RoutedEventArgs e) => ViewModel.TransformFlipHorizontal();
    private void MenuTransformFlipV_Click(object sender, RoutedEventArgs e) => ViewModel.TransformFlipVertical();
    private void MenuTransformRot90_Click(object sender, RoutedEventArgs e) => ViewModel.TransformRotate90CW();

    private void MenuAddLayer_Click(object sender, RoutedEventArgs e) => ViewModel.AddPaintLayer();
    private void MenuAddGroup_Click(object sender, RoutedEventArgs e) => ViewModel.AddGroupLayer();
    private void MenuGroupActive_Click(object sender, RoutedEventArgs e) => ViewModel.GroupActiveLayer();
    private void MenuDuplicateLayer_Click(object sender, RoutedEventArgs e) => ViewModel.DuplicateActiveLayer();
    private void MenuShiftLayerUp_Click(object sender, RoutedEventArgs e) => ViewModel.ShiftActiveLayer(1);
    private void MenuShiftLayerDown_Click(object sender, RoutedEventArgs e) => ViewModel.ShiftActiveLayer(-1);
    private void MenuMaskWhite_Click(object sender, RoutedEventArgs e) => ViewModel.CreateLayerMask(InkLayerMaskSource.White);
    private void MenuMaskBlack_Click(object sender, RoutedEventArgs e) => ViewModel.CreateLayerMask(InkLayerMaskSource.Black);
    private void MenuMaskRevealSel_Click(object sender, RoutedEventArgs e) => ViewModel.CreateLayerMask(InkLayerMaskSource.RevealSelection);
    private void MenuMaskHideSel_Click(object sender, RoutedEventArgs e) => ViewModel.CreateLayerMask(InkLayerMaskSource.HideSelection);
    private void MenuMaskSolo_Click(object sender, RoutedEventArgs e) => ViewModel.ToggleMaskSoloPreview();
    private void MenuMaskInvert_Click(object sender, RoutedEventArgs e) => ViewModel.InvertLayerMask();
    private void MenuMaskToggle_Click(object sender, RoutedEventArgs e) { if (ViewModel.ActiveLayerId != Guid.Empty) ViewModel.ToggleLayerMaskEnabled(ViewModel.ActiveLayerId); }
    private void MenuMaskApply_Click(object sender, RoutedEventArgs e) => ViewModel.RemoveLayerMask(true);
    private void MenuMaskDiscard_Click(object sender, RoutedEventArgs e) => ViewModel.RemoveLayerMask(false);
    private void MenuToggleClip_Click(object sender, RoutedEventArgs e) => ViewModel.ToggleActiveClip();
    private void MenuToggleAlphaLock_Click(object sender, RoutedEventArgs e) => ViewModel.ToggleActiveAlphaLock();
    private void MenuGradientMap_Click(object sender, RoutedEventArgs e) => ViewModel.RequestShowGradientPanel();
    private void MenuMergeDown_Click(object sender, RoutedEventArgs e) => ViewModel.MergeDown();
    private void MenuMergeGroup_Click(object sender, RoutedEventArgs e) => ViewModel.MergeGroup();
    private void MenuMergeVisible_Click(object sender, RoutedEventArgs e) => ViewModel.MergeVisible();
    private void MenuDeleteLayer_Click(object sender, RoutedEventArgs e) => ViewModel.RemoveActiveLayer();

    private void MenuTool_Click(object sender, RoutedEventArgs e)
    {
        if (sender is MenuFlyoutItem { Tag: string tag } && Enum.TryParse<InkTool>(tag, out var tool))
        {
            ViewModel.SelectTool(tool);
        }
    }

    private void MenuBrushLibrary_Click(object sender, RoutedEventArgs e) => ViewModel.RequestShowBrushLibrary();
    private void MenuBrushParams_Click(object sender, RoutedEventArgs e) => ViewModel.RequestShowBrushParameters();
    private void MenuSwapColors_Click(object sender, RoutedEventArgs e) => ViewModel.SwapColors();
    private void MenuResetColors_Click(object sender, RoutedEventArgs e) => ViewModel.ResetColors();

    private void MenuSelectAll_Click(object sender, RoutedEventArgs e) => ViewModel.SelectAll();
    private void MenuClearSelection_Click(object sender, RoutedEventArgs e) => ViewModel.ClearSelection();
    private void MenuInvertSelection_Click(object sender, RoutedEventArgs e) => ViewModel.InvertSelection();
    private void MenuSelectAlpha_Click(object sender, RoutedEventArgs e) { if (ViewModel.ActiveLayerId != Guid.Empty) ViewModel.SelectLayerAlpha(ViewModel.ActiveLayerId); }
    private void MenuRefineSelection_Click(object sender, RoutedEventArgs e) => ViewModel.RequestRefineSelectionDialog();

    private void MenuFit_Click(object sender, RoutedEventArgs e) => ViewModel.FitToWindow();
    private void MenuActual_Click(object sender, RoutedEventArgs e) => ViewModel.ActualPixels();
    private void MenuZoomIn_Click(object sender, RoutedEventArgs e) => ViewModel.ZoomIn();
    private void MenuZoomOut_Click(object sender, RoutedEventArgs e) => ViewModel.ZoomOut();
    private void MenuFlipH_Click(object sender, RoutedEventArgs e) => ViewModel.FlipViewHorizontal();
    private void MenuFlipV_Click(object sender, RoutedEventArgs e) => ViewModel.FlipViewVertical();
    private void MenuRotateLeft_Click(object sender, RoutedEventArgs e) => ViewModel.RotateViewLeft15();
    private void MenuRotateRight_Click(object sender, RoutedEventArgs e) => ViewModel.RotateViewRight15();
    private void MenuResetOrientation_Click(object sender, RoutedEventArgs e) => ViewModel.ResetViewOrientation();
    private void MenuFullscreen_Click(object sender, RoutedEventArgs e) => ToggleFullscreen();

    private void MenuDetachPanel_Click(object sender, RoutedEventArgs e)
    {
        if (sender is MenuFlyoutItem { Tag: string tag } && Enum.TryParse<StudioPanelKind>(tag, out var kind))
        {
            Studio.DetachPanel(kind);
        }
    }

    private void MenuReferenceImage_Click(object sender, RoutedEventArgs e) => ShowReferenceImage();

    private void ShowReferenceImage()
    {
        if (_referenceImage == null)
        {
            _referenceImage = new ReferenceImageWindow(this, WindowRootGrid.RequestedTheme);
            _referenceImage.Closed += (_, _) => _referenceImage = null;
        }
        _referenceImage.Activate();
    }

    private void MenuTheme_Click(object sender, RoutedEventArgs e)
    {
        if (sender is MenuFlyoutItem { Tag: string tag } && Enum.TryParse<ElementTheme>(tag, out var theme))
        {
            WindowRootGrid.RequestedTheme = theme;
            _referenceImage?.UpdateTheme(theme);
            ApplyTitleBarCaptionColors();
        }
    }

    private void MenuShortcuts_Click(object sender, RoutedEventArgs e) => ViewModel.RequestShortcutsDialog();

    private async void MenuDiagnostics_Click(object sender, RoutedEventArgs e)
    {
        if (WindowRootGrid.XamlRoot == null) return;

        var statusText = new TextBlock
        {
            TextWrapping = TextWrapping.Wrap,
            IsTextSelectionEnabled = true,
            Margin = new Thickness(0, 4, 0, 0),
        };

        void RefreshStatus()
        {
            if (!DebugLog.Enabled)
            {
                statusText.Text = "状态：未开启";
                return;
            }
            string path = DebugLog.CurrentFilePath ?? DebugLog.LogDirectory;
            statusText.Text = $"状态：记录中\n日志文件：{path}\n已写入 {DebugLog.LinesWritten:N0} 行 · " +
                $"{DebugLog.BytesWritten / 1024.0:N1} KB" +
                (DebugLog.DroppedLines > 0 ? $"\n因写入过快丢弃 {DebugLog.DroppedLines:N0} 行" : string.Empty);
        }

        var toggle = new ToggleSwitch
        {
            Header = "详细日志",
            OnContent = "开启",
            OffContent = "关闭",
            IsOn = DebugLog.Enabled,
        };

        bool suppressToggle = false;
        toggle.Toggled += (_, _) =>
        {
            if (suppressToggle) return;
            try
            {
                DebugLog.SetEnabled(toggle.IsOn,
                    toggle.IsOn ? "用户在「帮助 → 调试检测」中开启" : "用户在「帮助 → 调试检测」中关闭");
            }
            catch (Exception ex)
            {
                suppressToggle = true;
                toggle.IsOn = !toggle.IsOn;
                suppressToggle = false;
                statusText.Text = $"无法写入日志：{ex.Message}";
                return;
            }
            RefreshStatus();
        };

        var penChannel = new ComboBox
        {
            Header = "笔输入通道（排查落笔延迟）",
            HorizontalAlignment = HorizontalAlignment.Stretch,
            SelectedIndex = (int)Studio.CanvasControl.CurrentPenInputChannel,
        };
        penChannel.Items.Add("专用线程输入源（默认）");
        penChannel.Items.Add("界面线程输入源");
        penChannel.Items.Add("路由输入（XAML）");
        penChannel.SelectionChanged += (_, _) =>
        {
            if (penChannel.SelectedIndex < 0) return;
            Studio.CanvasControl.SetPenInputChannel((PenInputChannel)penChannel.SelectedIndex);
        };

        var penHint = new TextBlock
        {
            Text = "三条通道最终都走同一套落笔代码，差别只在事件由哪个线程、哪一层投递。" +
                "如果换一条通道后落笔不再延迟，问题就在投递层而不是绘制逻辑。",
            TextWrapping = TextWrapping.Wrap,
            Opacity = 0.8,
        };

        var openFolder = new Button { Content = "打开日志文件夹" };
        openFolder.Click += async (_, _) =>
        {
            try
            {
                Directory.CreateDirectory(DebugLog.LogDirectory);
                await Launcher.LaunchFolderPathAsync(DebugLog.LogDirectory);
            }
            catch (Exception ex)
            {
                statusText.Text = $"无法打开日志文件夹：{ex.Message}";
            }
        };

        var clearLogs = new Button { Content = "清空日志", Margin = new Thickness(8, 0, 0, 0) };
        clearLogs.Click += (_, _) =>
        {
            try
            {
                DebugLog.ClearLogs();
            }
            catch (Exception ex)
            {
                statusText.Text = $"清空日志失败：{ex.Message}";
                return;
            }
            RefreshStatus();
        };

        var actions = new StackPanel { Orientation = Orientation.Horizontal };
        actions.Children.Add(openFolder);
        actions.Children.Add(clearLogs);

        var details = new StackPanel { Spacing = 8 };
        details.Children.Add(new TextBlock
        {
            Text = "开启后会记录笔输入事件、帧调度间隔、引擎调用耗时和自动恢复副本的抓取过程，" +
                "用于排查下笔卡顿、掉帧或卡死。日志写入后台线程，但持续记录仍会增加少量开销；" +
                "排查结束后请关闭。日志只保存在本机。",
            TextWrapping = TextWrapping.Wrap,
        });
        details.Children.Add(toggle);
        details.Children.Add(penChannel);
        details.Children.Add(penHint);
        details.Children.Add(statusText);
        details.Children.Add(actions);
        RefreshStatus();

        var dialog = new ContentDialog
        {
            XamlRoot = WindowRootGrid.XamlRoot,
            Title = "调试检测",
            CloseButtonText = "关闭",
            DefaultButton = ContentDialogButton.Close,
            Content = new ScrollViewer { Content = details, MaxHeight = 420 },
        };
        await dialog.ShowAsync();
    }

    private async void MenuAbout_Click(object sender, RoutedEventArgs e)
    {
        var assembly = typeof(MainWindow).Assembly;
        string product = assembly.GetCustomAttribute<AssemblyProductAttribute>()!.Product;
        string version = assembly.GetCustomAttribute<AssemblyInformationalVersionAttribute>()?.InformationalVersion
            ?? assembly.GetName().Version!.ToString(3);
        string copyright = assembly.GetCustomAttribute<AssemblyCopyrightAttribute>()!.Copyright;
        var noticesLink = new HyperlinkButton { Content = "查看第三方许可与署名", Padding = new Thickness(0) };
        noticesLink.Click += async (_, _) =>
        {
            string path = Path.Combine(AppContext.BaseDirectory, "THIRD-PARTY-NOTICES.txt");
            await Launcher.LaunchFileAsync(await Windows.Storage.StorageFile.GetFileFromPathAsync(path));
        };

        var details = new StackPanel { Spacing = 8 };
        details.Children.Add(new TextBlock { Text = $"版本 {version}  ·  MIT License" });
        details.Children.Add(new TextBlock { Text = copyright });
        details.Children.Add(noticesLink);
        details.Children.Add(new Expander
        {
            Header = "GPU 渲染信息",
            Content = new TextBlock
            {
                Text = ViewModel.Session.GetGpuInfoJson() ?? "Direct3D 12",
                TextWrapping = TextWrapping.Wrap,
                IsTextSelectionEnabled = true,
            },
        });

        var dialog = new ContentDialog
        {
            XamlRoot = WindowRootGrid.XamlRoot,
            Title = product,
            CloseButtonText = "确定",
            Content = details,
        };
        await dialog.ShowAsync();
    }
}
