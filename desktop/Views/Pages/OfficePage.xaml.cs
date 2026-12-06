using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Threading;
using UnifiedConsole.Desktop.Helpers;
using UnifiedConsole.Desktop.Services;
using UnifiedConsole.Desktop.ViewModels.Pages;
using Wpf.Ui.Abstractions.Controls;
using Wpf.Ui.Controls;

namespace UnifiedConsole.Desktop.Views.Pages;

public partial class OfficePage : INavigableView<OfficeViewModel>
{
    private readonly DispatcherTimer _timer;
    private readonly ConsoleConfigService _config;
    private NavigationView? _hostNav;
    private int _prevComposerTextLength;
    private int _mentionTriggerCaretIndex = -1;
    private bool _suppressMentionTrigger;

    public OfficeViewModel ViewModel { get; }

    public OfficePage(OfficeViewModel viewModel, ConsoleConfigService config)
    {
        ViewModel = viewModel;
        _config = config;
        DataContext = this;
        InitializeComponent();

        ViewModel.ThreadMarkdownChanged += md => ThreadReader.SetMarkdown(md, _config.Current.UseDarkTheme);
        ViewModel.FilePreviewMarkdownChanged += md => FileInboxReader.SetMarkdown(md, _config.Current.UseDarkTheme);
        ViewModel.FocusComposerRequested += () => Dispatcher.BeginInvoke(() => ComposerInput.Focus());
        ViewModel.ScrollChatToEndRequested += () => Dispatcher.BeginInvoke(() => ChatScrollViewer.ScrollToEnd(), DispatcherPriority.Background);

        _timer = new DispatcherTimer { Interval = TimeSpan.FromSeconds(5) };
        _timer.Tick += async (_, _) => await ViewModel.RefreshAllAsync();

        Loaded += async (_, _) =>
        {
            AttachHostNavSizing();
            await ViewModel.RefreshAllAsync();
            _timer.Start();
        };
        Unloaded += (_, _) =>
        {
            _timer.Stop();
            if (_hostNav is not null)
            {
                _hostNav.SizeChanged -= HostNav_OnSizeChanged;
                _hostNav = null;
            }
        };
    }

    private void AttachHostNavSizing()
    {
        DependencyObject? cur = this;
        while (cur is not null)
        {
            if (cur is NavigationView nav)
            {
                if (!ReferenceEquals(_hostNav, nav))
                {
                    if (_hostNav is not null) _hostNav.SizeChanged -= HostNav_OnSizeChanged;
                    _hostNav = nav;
                    _hostNav.SizeChanged += HostNav_OnSizeChanged;
                }
                SyncRootGridHeight();
                return;
            }
            cur = VisualTreeHelper.GetParent(cur);
        }
    }

    private void HostNav_OnSizeChanged(object sender, SizeChangedEventArgs e) => SyncRootGridHeight();

    private void SyncRootGridHeight()
    {
        if (_hostNav is null) return;
        var h = _hostNav.ActualHeight - _hostNav.Padding.Top - _hostNav.Padding.Bottom;
        if (h > 100)
        {
            OfficeRootGrid.Height = h;
        }
    }

    private void ChatArea_OnPreviewDragOver(object sender, DragEventArgs e)
    {
        if (e.Data.GetDataPresent(DataFormats.FileDrop))
        {
            e.Effects = DragDropEffects.Copy;
            e.Handled = true;
        }
        else
        {
            e.Effects = DragDropEffects.None;
        }
    }

    private void ChatArea_OnDrop(object sender, DragEventArgs e)
    {
        if (!e.Data.GetDataPresent(DataFormats.FileDrop)) return;
        if (e.Data.GetData(DataFormats.FileDrop) is string[] files)
        {
            foreach (var f in files)
            {
                ViewModel.AddPendingFile(f);
            }
        }
        e.Handled = true;
        ComposerInput.Focus();
    }

    private void AttachFileButton_OnClick(object sender, RoutedEventArgs e)
    {
        var dlg = new Microsoft.Win32.OpenFileDialog
        {
            Title = "选择要发送的图片或文件",
            Multiselect = true,
            Filter = "图片与文档|*.png;*.jpg;*.jpeg;*.gif;*.webp;*.bmp;*.md;*.txt;*.json;*.pdf|图片文件|*.png;*.jpg;*.jpeg;*.gif;*.webp;*.bmp|所有文件|*.*"
        };
        if (dlg.ShowDialog() == true)
        {
            foreach (var f in dlg.FileNames)
            {
                ViewModel.AddPendingFile(f);
            }
            ComposerInput.Focus();
        }
    }

    private void RecipientPickerButton_OnClick(object sender, RoutedEventArgs e)
    {
        _mentionTriggerCaretIndex = -1;
        MentionPopup.IsOpen = !MentionPopup.IsOpen;
    }

    private void ComposerInput_OnTextChanged(object sender, TextChangedEventArgs e)
    {
        var text = ComposerInput.Text ?? string.Empty;
        var currentLen = text.Length;
        if (!_suppressMentionTrigger && currentLen > _prevComposerTextLength)
        {
            var caret = ComposerInput.CaretIndex;
            if (caret > 0 && caret <= text.Length && (text[caret - 1] == '@' || text[caret - 1] == '＠'))
            {
                _mentionTriggerCaretIndex = caret - 1;
                MentionPopup.IsOpen = true;
            }
        }
        _prevComposerTextLength = currentLen;
    }

    private async void ComposerInput_OnPreviewKeyDown(object sender, KeyEventArgs e)
    {
        if (e.Key == Key.V && Keyboard.Modifiers.HasFlag(ModifierKeys.Control))
        {
            if (Clipboard.ContainsImage())
            {
                var img = Clipboard.GetImage();
                if (img is not null && ViewModel.AddPendingClipboardImage(img))
                {
                    e.Handled = true;
                    return;
                }
            }
            else if (Clipboard.ContainsFileDropList())
            {
                var files = Clipboard.GetFileDropList();
                var added = false;
                foreach (var f in files)
                {
                    if (!string.IsNullOrWhiteSpace(f) && ViewModel.AddPendingFile(f))
                    {
                        added = true;
                    }
                }
                if (added)
                {
                    e.Handled = true;
                    return;
                }
            }
        }

        if (MentionPopup.IsOpen && e.Key == Key.Escape)
        {
            e.Handled = true;
            CloseMentionPopup(refocusInput: true);
            return;
        }

        if (e.Key != Key.Enter) return;

        if (MentionPopup.IsOpen)
        {
            e.Handled = true;
            CloseMentionPopup(refocusInput: true);
            return;
        }

        e.Handled = true;

        if (Keyboard.Modifiers.HasFlag(ModifierKeys.Control))
        {
            var text = ComposerInput.Text ?? string.Empty;
            var selStart = ComposerInput.SelectionStart;
            var selLen = ComposerInput.SelectionLength;
            var updated = text.Remove(selStart, selLen).Insert(selStart, "\n");
            ComposerInput.Text = updated;
            ViewModel.ComposerText = updated;
            ComposerInput.CaretIndex = selStart + 1;
            return;
        }

        await ViewModel.SendMessageAsync();
    }

    private void MentionPopup_OnPreviewKeyDown(object sender, KeyEventArgs e)
    {
        if (e.Key == Key.Escape || e.Key == Key.Enter)
        {
            e.Handled = true;
            CloseMentionPopup(refocusInput: true);
        }
    }

    private void MentionDoneButton_OnClick(object sender, RoutedEventArgs e)
    {
        CloseMentionPopup(refocusInput: true);
    }

    private async void ChangeMemberAvatarButton_OnClick(object sender, RoutedEventArgs e)
    {
        var dlg = new Microsoft.Win32.OpenFileDialog
        {
            Title = "选择成员头像图片",
            Filter = "图片文件 (*.png;*.jpg;*.jpeg;*.webp;*.bmp)|*.png;*.jpg;*.jpeg;*.webp;*.bmp|所有文件 (*.*)|*.*"
        };
        if (dlg.ShowDialog() == true)
        {
            await ViewModel.SetSelectedMemberAvatarFromFileAsync(dlg.FileName);
        }
    }

    private void MentionPopup_OnClosed(object? sender, EventArgs e)
    {
        StripTriggerAtChar();
    }

    private void CloseMentionPopup(bool refocusInput)
    {
        if (MentionPopup.IsOpen)
        {
            MentionPopup.IsOpen = false;
        }
        StripTriggerAtChar();
        if (refocusInput)
        {
            Dispatcher.BeginInvoke(() => ComposerInput.Focus());
        }
    }

    private void StripTriggerAtChar()
    {
        var idx = _mentionTriggerCaretIndex;
        _mentionTriggerCaretIndex = -1;
        if (idx < 0) return;

        var text = ComposerInput.Text ?? string.Empty;
        if (idx < text.Length && (text[idx] == '@' || text[idx] == '＠'))
        {
            _suppressMentionTrigger = true;
            try
            {
                var updated = text.Remove(idx, 1);
                ComposerInput.Text = updated;
                ViewModel.ComposerText = updated;
                ComposerInput.CaretIndex = Math.Min(idx, updated.Length);
                _prevComposerTextLength = updated.Length;
            }
            finally
            {
                _suppressMentionTrigger = false;
            }
        }
    }
}
