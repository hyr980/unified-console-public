using System.Windows.Media;
using System.Windows.Media.Imaging;
using UnifiedConsole.Desktop.Models;
using UnifiedConsole.Desktop.Services;
using UnifiedConsole.Desktop.Views.Pages;

namespace UnifiedConsole.Desktop.ViewModels.Pages;

public sealed partial class OfficeMemberCardVm : ObservableObject
{
    public string Id { get; init; } = string.Empty;
    public string RawNick { get; init; } = string.Empty;
    public string DisplayName { get; init; } = string.Empty;
    public string AvatarInitial => DisplayName.Length > 0 ? DisplayName[..1].ToUpperInvariant() : "?";
    public ImageSource? AvatarImage { get; init; }
    public bool HasAvatarImage => AvatarImage is not null;
    public string AccentHex { get; init; } = "#5865F2";
    public string Model { get; init; } = string.Empty;
    public string Presence { get; init; } = "offline";
    public string Busy { get; init; } = string.Empty;
    public string HostEndpoint { get; init; } = string.Empty;
    public bool AliveViaMcp { get; init; }
    public bool IsOnline => string.Equals(Presence, "online", StringComparison.OrdinalIgnoreCase);
    public bool IsReachableOnline => IsOnline || AliveViaMcp;
    public string PresenceDotHex => IsOnline ? "#23A55A" : (AliveViaMcp ? "#F0B232" : "#80848E");
    public bool IsBoss => string.Equals(Id, "boss", StringComparison.OrdinalIgnoreCase);

    public BindingRecord? OfficeBinding { get; init; }
    public bool HasBinding => OfficeBinding is not null;
    public string BindingBadge => OfficeBinding is not null
        ? $"已绑 {(OfficeBinding.SessionId.Length > 14 ? OfficeBinding.SessionId[..12] + "…" : OfficeBinding.SessionId)} (v{OfficeBinding.Version})"
        : "未绑定会话";

    public string StatusSubtitle
    {
        get
        {
            var p = IsOnline ? "在线" : (AliveViaMcp ? "在线（未连）" : "离线");
            var b = string.IsNullOrWhiteSpace(Busy) ? string.Empty : $" · {Busy}";
            var m = string.IsNullOrWhiteSpace(Model) ? string.Empty : $" · {Model}";
            return $"{p}{b}{m}";
        }
    }
}

public sealed class PendingAttachmentVm
{
    public string Id { get; init; } = Guid.NewGuid().ToString("N");
    public string FileName { get; init; } = string.Empty;
    public string FilePath { get; init; } = string.Empty;
    public bool IsImage { get; init; }
}

public sealed partial class RecipientChipVm : ObservableObject
{
    public string Id { get; }
    public string Label { get; }
    public string SubLabel { get; }
    public string ToolTipText { get; }

    [ObservableProperty]
    private bool _isSelected;

    public RecipientChipVm(string id, string label, string? subLabel = null, string? toolTipText = null)
    {
        Id = id;
        Label = label;
        SubLabel = subLabel ?? string.Empty;
        ToolTipText = toolTipText ?? id;
    }
}

public sealed partial class OfficeMessageVm : ObservableObject
{
    public long Seq { get; init; }
    public string Id { get; init; } = string.Empty;
    public string Source { get; init; } = string.Empty;
    public bool IsFromBoss => string.Equals(Source, "boss", StringComparison.OrdinalIgnoreCase);
    public string SenderName { get; init; } = string.Empty;
    public string AvatarInitial => SenderName.Length > 0 ? SenderName[..1].ToUpperInvariant() : "?";
    public ImageSource? AvatarImage { get; init; }
    public bool HasAvatarImage => AvatarImage is not null;
    public string AccentHex { get; init; } = "#5865F2";
    public string TargetsText { get; init; } = string.Empty;
    public string TypeBadge { get; init; } = string.Empty;
    public bool ShowTypeBadge => !string.IsNullOrWhiteSpace(TypeBadge);
    public string TimeText { get; init; } = string.Empty;
    public bool ShowHeader { get; init; } = true;

    public bool IsLong { get; init; }
    public string PreviewText { get; init; } = string.Empty;
    public string FullText { get; init; } = string.Empty;
    public int TotalLines { get; init; }
    public List<string> Headings { get; init; } = [];
    public bool HasHeadings => Headings.Count > 0;
    public List<string> DocPaths { get; init; } = [];
    public bool HasDocs => DocPaths.Count > 0;
    public List<string> ImagePaths { get; init; } = [];
    public bool HasImages => ImagePaths.Count > 0;

    [ObservableProperty]
    private bool _isInlineExpanded;

    public string DisplayedText => IsInlineExpanded || !IsLong ? FullText : PreviewText;
    public string ExpandLabel => IsInlineExpanded ? "收起正文" : $"展开全文（{TotalLines} 行）";

    [RelayCommand]
    private void ToggleInlineExpand()
    {
        IsInlineExpanded = !IsInlineExpanded;
        OnPropertyChanged(nameof(DisplayedText));
        OnPropertyChanged(nameof(ExpandLabel));
    }
}

public partial class OfficeViewModel : ObservableObject
{
    private static readonly string[] PinchLines =
    [
        "@豆包 捏一下豆馅，汇报一下今天摸鱼没？",
        "@豆包 🤏 掐豆馅检查！Work 模式今天稳不稳？",
        "@豆包 过来冒个泡，别在角落里装死。"
    ];

    private readonly ConsoleConfigService _config;
    private readonly ControlApiClient _control;
    private readonly OfficeApiClient _office;
    private readonly MockDataService _mock;
    private readonly NavigationContextService _nav;
    private readonly BackendProcessHost _processHost;
    private readonly MemberProfileStore _profiles;
    private CancellationTokenSource? _memberSelectCts;
    private int _pinchCursor;

    [ObservableProperty]
    private string _activeChannel = "all"; // all | files | tasks | alerts

    [ObservableProperty]
    private bool _hideOfflineMembers;

    [ObservableProperty]
    private string? _filterMemberId;

    [ObservableProperty]
    private string _channelTitle = "# 全部动态";

    [ObservableProperty]
    private string _channelSubtitle = "紧凑群聊流 · 长消息自动折叠为摘要卡片，点击右侧 Thread 看全文";

    [ObservableProperty]
    private bool _isShowingOfflineMock;

    [ObservableProperty]
    private string _connectionWarning = string.Empty;

    [ObservableProperty]
    private ObservableCollection<OfficeMemberCardVm> _allMembers = [];

    [ObservableProperty]
    private ObservableCollection<OfficeMemberCardVm> _visibleMembers = [];

    [ObservableProperty]
    private OfficeMemberCardVm? _selectedMember;

    [ObservableProperty]
    private ObservableCollection<SessionRecord> _availableSessions = [];

    [ObservableProperty]
    private SessionRecord? _selectedSessionToBind;

    [ObservableProperty]
    private string _manualSessionId = string.Empty;

    [ObservableProperty]
    private string _bindingFeedback = string.Empty;

    [ObservableProperty]
    private BindingRecord? _conflictCurrentBinding;

    [ObservableProperty]
    private bool _hasBindingConflict;

    [ObservableProperty]
    private ObservableCollection<OfficeMessageVm> _messages = [];

    [ObservableProperty]
    private ObservableCollection<FileInboxItem> _fileInboxItems = [];

    [ObservableProperty]
    private FileInboxItem? _selectedFileInboxItem;

    [ObservableProperty]
    private ObservableCollection<OfficeTask> _tasks = [];

    [ObservableProperty]
    private ObservableCollection<OfficeAlert> _alerts = [];

    public ObservableCollection<PendingAttachmentVm> PendingAttachments { get; } = [];
    public bool HasPendingAttachments => PendingAttachments.Count > 0;

    [ObservableProperty]
    private string _composerText = string.Empty;

    [ObservableProperty]
    private string _composerTarget = "@all";

    [ObservableProperty]
    private string _composerTargetSummary = "@全体";

    [ObservableProperty]
    private bool _isTaskMode;

    [ObservableProperty]
    private string _taskTitleInput = string.Empty;

    [ObservableProperty]
    private int _taskTimeoutMinutes = 30;

    [ObservableProperty]
    private string _sendReceiptBanner = string.Empty;

    [ObservableProperty]
    private OfficeMessageVm? _replyingToMessage;

    [ObservableProperty]
    private bool _onlyShowLongCards;

    [ObservableProperty]
    private int _visibleMessageLimit = 15;

    [ObservableProperty]
    private int _hiddenOlderMessageCount;

    private List<OfficeMessage> _lastRawMessages = [];

    private DateTime _lastAutoToday = DateTime.Today;

    [ObservableProperty]
    private DateTime _selectedFeedDate = DateTime.Today;

    [ObservableProperty]
    private bool _showAllDates;

    // Right drawer mode: "members" (list) | "memberDetail" (2nd-level member card: binding + emotion) | "thread" (Markdown reader)
    [ObservableProperty]
    private string _rightDrawerMode = "members";

    [ObservableProperty]
    private string _memberDetailTab = "binding"; // binding | emotion

    [ObservableProperty]
    private bool _isRightPaneVisible = true;

    [ObservableProperty]
    private string _dockServiceSummary = "探活中...";

    [ObservableProperty]
    private bool _isDockServiceHealthy;

    [ObservableProperty]
    private string _membersHeaderText = "成员名单";

    [ObservableProperty]
    private EmotionSnapshot? _memberEmotion;

    [ObservableProperty]
    private bool _isMemberEmotionEmpty;

    [ObservableProperty]
    private bool _memberEmotionInjection = true;

    [ObservableProperty]
    private double _memberEmotionSensitivity = 0.6;

    [ObservableProperty]
    private string _memberEmotionFeedback = string.Empty;

    [ObservableProperty]
    private string _editingMemberNick = string.Empty;

    [ObservableProperty]
    private string _profileFeedback = string.Empty;

    [ObservableProperty]
    private string _threadTitle = "详情阅读";

    [ObservableProperty]
    private string _threadSubtitle = string.Empty;

    [ObservableProperty]
    private string _threadMarkdown = string.Empty;

    [ObservableProperty]
    private string? _lightboxImagePath;

    public bool IsAllChannel => ActiveChannel == "all";
    public bool IsFilesChannel => ActiveChannel == "files";
    public bool IsTasksChannel => ActiveChannel == "tasks";
    public bool IsAlertsChannel => ActiveChannel == "alerts";
    public bool IsMemberDrawer => RightDrawerMode == "members";
    public bool IsMemberDetailDrawer => RightDrawerMode == "memberDetail";
    public bool IsThreadDrawer => RightDrawerMode == "thread";
    public bool IsMemberBindingTab => MemberDetailTab == "binding";
    public bool IsMemberEmotionTab => MemberDetailTab == "emotion";
    public bool IsLightboxOpen => !string.IsNullOrWhiteSpace(LightboxImagePath);
    public bool SelectedMemberCanBind => SelectedMember is { IsBoss: false };
    public bool IsReplying => ReplyingToMessage is not null;
    public bool HasMoreOlderMessages => HiddenOlderMessageCount > 0;
    public string LoadMoreMessagesLabel => $"↑ 加载更早 15 条消息（还有 {HiddenOlderMessageCount} 条）";
    public string FeedDateLabel => ShowAllDates
        ? "全部日期"
        : (SelectedFeedDate.Date == DateTime.Today ? $"今天 · {SelectedFeedDate:MM-dd}" : SelectedFeedDate.ToString("yyyy-MM-dd"));
    public bool CanGoNextFeedDate => !ShowAllDates && SelectedFeedDate.Date < DateTime.Today;
    public bool IsViewingToday => !ShowAllDates && SelectedFeedDate.Date == DateTime.Today;
    public string FeedScopeToggleLabel => ShowAllDates ? "回今天" : "全部";
    private string? ActiveFeedDateParam => ShowAllDates ? null : SelectedFeedDate.ToString("yyyyMMdd");

    partial void OnSelectedFeedDateChanged(DateTime value)
    {
        OnPropertyChanged(nameof(FeedDateLabel));
        OnPropertyChanged(nameof(CanGoNextFeedDate));
        OnPropertyChanged(nameof(IsViewingToday));
        VisibleMessageLimit = 15;
        _ = RefreshMessagesOnlyAsync();
    }

    partial void OnShowAllDatesChanged(bool value)
    {
        OnPropertyChanged(nameof(FeedDateLabel));
        OnPropertyChanged(nameof(CanGoNextFeedDate));
        OnPropertyChanged(nameof(IsViewingToday));
        OnPropertyChanged(nameof(FeedScopeToggleLabel));
        VisibleMessageLimit = 15;
        _ = RefreshMessagesOnlyAsync();
    }

    partial void OnHiddenOlderMessageCountChanged(int value)
    {
        OnPropertyChanged(nameof(HasMoreOlderMessages));
        OnPropertyChanged(nameof(LoadMoreMessagesLabel));
    }

    public IReadOnlyList<string> RecipientTargets { get; private set; } = ["@all"];
    public ObservableCollection<RecipientChipVm> RecipientChips { get; private set; } =
    [
        new RecipientChipVm("@all", "@全体", "@all", "@all · 全体成员") { IsSelected = true }
    ];

    public event Action<string>? ThreadMarkdownChanged;
    public event Action<string>? FilePreviewMarkdownChanged;
    public event Action? FocusComposerRequested;
    public event Action? ScrollChatToEndRequested;

    public OfficeViewModel(
        ConsoleConfigService config,
        ControlApiClient control,
        OfficeApiClient office,
        MockDataService mock,
        NavigationContextService nav,
        BackendProcessHost processHost,
        MemberProfileStore profiles)
    {
        _config = config;
        _control = control;
        _office = office;
        _mock = mock;
        _nav = nav;
        _processHost = processHost;
        _profiles = profiles;
        _nav.OfficeMemberRequested += OnExternalMemberRequested;
        _processHost.HostStateChanged += () => _ = RefreshAllAsync();
    }

    private void OnExternalMemberRequested(string agentId)
    {
        var match = AllMembers.FirstOrDefault(m => string.Equals(m.Id, agentId, StringComparison.OrdinalIgnoreCase));
        if (match is not null)
        {
            SelectedMember = match;
            RightDrawerMode = "memberDetail";
        }
    }

    partial void OnHideOfflineMembersChanged(bool value) => ApplyMemberFilter();
    partial void OnOnlyShowLongCardsChanged(bool value) => _ = RefreshMessagesOnlyAsync();
    partial void OnReplyingToMessageChanged(OfficeMessageVm? value) => OnPropertyChanged(nameof(IsReplying));
    partial void OnSelectedSessionToBindChanged(SessionRecord? value)
    {
        if (value is not null)
        {
            ManualSessionId = value.SessionId;
        }
    }
    partial void OnFilterMemberIdChanged(string? value)
    {
        UpdateChannelHeader();
        _ = RefreshMessagesOnlyAsync();
    }

    partial void OnActiveChannelChanged(string value)
    {
        OnPropertyChanged(nameof(IsAllChannel));
        OnPropertyChanged(nameof(IsFilesChannel));
        OnPropertyChanged(nameof(IsTasksChannel));
        OnPropertyChanged(nameof(IsAlertsChannel));
        UpdateChannelHeader();
    }

    partial void OnRightDrawerModeChanged(string value)
    {
        OnPropertyChanged(nameof(IsMemberDrawer));
        OnPropertyChanged(nameof(IsMemberDetailDrawer));
        OnPropertyChanged(nameof(IsThreadDrawer));
    }

    partial void OnMemberDetailTabChanged(string value)
    {
        OnPropertyChanged(nameof(IsMemberBindingTab));
        OnPropertyChanged(nameof(IsMemberEmotionTab));
    }

    partial void OnLightboxImagePathChanged(string? value) => OnPropertyChanged(nameof(IsLightboxOpen));

    partial void OnSelectedFileInboxItemChanged(FileInboxItem? value)
    {
        if (value is null) return;
        var md = LoadInboxDocumentContent(value);
        FilePreviewMarkdownChanged?.Invoke(md);
    }

    private string? _lastEditedMemberId;

    partial void OnSelectedMemberChanged(OfficeMemberCardVm? value)
    {
        OnPropertyChanged(nameof(SelectedMemberCanBind));
        HasBindingConflict = false;
        ConflictCurrentBinding = null;
        BindingFeedback = string.Empty;
        if (value is null) return;
        ManualSessionId = value.OfficeBinding?.SessionId ?? string.Empty;
        if (!string.Equals(_lastEditedMemberId, value.Id, StringComparison.OrdinalIgnoreCase))
        {
            _lastEditedMemberId = value.Id;
            EditingMemberNick = value.RawNick ?? string.Empty;
            ProfileFeedback = string.Empty;
        }
        LoadEmotionForMember(value.Id);
        _ = LoadSessionsForSelectedMemberAsync(value);
    }

    [RelayCommand]
    public async Task SaveMemberNickAsync()
    {
        var target = SelectedMember;
        if (target is null) return;

        var nick = EditingMemberNick.Trim();
        _profiles.SetLocalNick(target.Id, nick);
        if (target.IsBoss)
        {
            ProfileFeedback = string.IsNullOrEmpty(nick) ? "已恢复默认显示名" : $"已保存本地昵称「{nick}」";
            await RefreshAllAsync();
            return;
        }

        var res = await _control.UpsertAgentNickAsync(target.Id, nick);
        if (res.Ok)
        {
            ProfileFeedback = string.IsNullOrEmpty(nick) ? "已清空昵称（将显示成员名字）" : $"已保存昵称「{nick}」";
        }
        else
        {
            ProfileFeedback = string.IsNullOrEmpty(nick)
                ? "已恢复默认显示名（控制面同步失败）"
                : $"已保存本地昵称「{nick}」（控制面同步失败：{res.Error}）";
        }
        await RefreshAllAsync();
    }

    [RelayCommand]
    public async Task ClearMemberAvatarAsync()
    {
        var target = SelectedMember;
        if (target is null) return;
        _profiles.SetAvatarBase64(target.Id, null);
        ProfileFeedback = "已清除自定义头像";
        await RefreshAllAsync();
    }

    public async Task SetSelectedMemberAvatarFromFileAsync(string filePath)
    {
        var target = SelectedMember;
        if (target is null || string.IsNullOrWhiteSpace(filePath)) return;
        try
        {
            var b64 = MemberProfileStore.EncodeAvatarFileToBase64(filePath);
            _profiles.SetAvatarBase64(target.Id, b64);
            ProfileFeedback = "头像已更新";
            await RefreshAllAsync();
        }
        catch (Exception ex)
        {
            ProfileFeedback = $"头像处理失败：{ex.Message}";
        }
    }

    [RelayCommand]
    public void OpenMemberDetail(OfficeMemberCardVm? member)
    {
        if (member is not null)
        {
            SelectedMember = member;
        }
        if (SelectedMember is null) return;
        IsRightPaneVisible = true;
        RightDrawerMode = "memberDetail";
    }

    [RelayCommand]
    public void ToggleRightPane() => IsRightPaneVisible = !IsRightPaneVisible;

    [RelayCommand]
    public void OpenTerminalAndLogs() => _nav.NavigateToPage(typeof(LogsPage));

    [RelayCommand]
    public void SwitchMemberDetailTab(string tab) => MemberDetailTab = tab;

    [RelayCommand]
    public void SaveMemberEmotionSettings()
    {
        if (MemberEmotion is not null)
        {
            MemberEmotion.EnableInjection = MemberEmotionInjection;
            MemberEmotion.Sensitivity = MemberEmotionSensitivity;
        }
        MemberEmotionFeedback = $"已保存「{SelectedMember?.DisplayName}」的情绪注入设置（Mock，待 Batch 2 接口）。";
    }

    private void LoadEmotionForMember(string? agentId)
    {
        MemberEmotionFeedback = string.Empty;
        var snap = string.IsNullOrWhiteSpace(agentId) ? null : _mock.GetEmotion(agentId);
        MemberEmotion = snap;
        if (snap is null)
        {
            IsMemberEmotionEmpty = true;
            MemberEmotionInjection = true;
            MemberEmotionSensitivity = 0.5;
        }
        else
        {
            IsMemberEmotionEmpty = false;
            MemberEmotionInjection = snap.EnableInjection;
            MemberEmotionSensitivity = snap.Sensitivity;
        }
    }

    [RelayCommand]
    public void ReplyToMessage(OfficeMessageVm? msg)
    {
        if (msg is null) return;
        ReplyingToMessage = msg;
        if (!string.IsNullOrWhiteSpace(msg.Source) && msg.Source != "boss" && RecipientTargets.Contains(msg.Source))
        {
            SelectSingleRecipient(msg.Source);
        }
        FocusComposerRequested?.Invoke();
    }

    [RelayCommand]
    public void CancelReply() => ReplyingToMessage = null;

    [RelayCommand]
    public void MentionMember(string? memberId)
    {
        if (string.IsNullOrWhiteSpace(memberId) || memberId == "boss") return;
        if (RecipientTargets.Contains(memberId))
        {
            SelectSingleRecipient(memberId);
        }
        FocusComposerRequested?.Invoke();
    }

    [RelayCommand]
    public void ToggleRecipient(RecipientChipVm? chip)
    {
        if (chip is null) return;
        if (string.Equals(chip.Id, "@all", StringComparison.OrdinalIgnoreCase))
        {
            foreach (var c in RecipientChips)
            {
                c.IsSelected = string.Equals(c.Id, "@all", StringComparison.OrdinalIgnoreCase);
            }
            ComposerTarget = "@all";
            return;
        }

        chip.IsSelected = !chip.IsSelected;
        var anyMemberSelected = RecipientChips.Any(c => !string.Equals(c.Id, "@all", StringComparison.OrdinalIgnoreCase) && c.IsSelected);
        foreach (var c in RecipientChips)
        {
            if (string.Equals(c.Id, "@all", StringComparison.OrdinalIgnoreCase))
            {
                c.IsSelected = !anyMemberSelected;
            }
        }
        SyncComposerTargetSummary();
    }

    private void SelectSingleRecipient(string targetId)
    {
        var matched = false;
        foreach (var c in RecipientChips)
        {
            var isMatch = string.Equals(c.Id, targetId, StringComparison.OrdinalIgnoreCase);
            c.IsSelected = isMatch;
            if (isMatch) matched = true;
        }
        if (!matched)
        {
            foreach (var c in RecipientChips)
            {
                c.IsSelected = string.Equals(c.Id, "@all", StringComparison.OrdinalIgnoreCase);
            }
        }
        SyncComposerTargetSummary();
    }

    private void SyncComposerTargetSummary()
    {
        var allChip = RecipientChips.FirstOrDefault(c => string.Equals(c.Id, "@all", StringComparison.OrdinalIgnoreCase));
        if (allChip is { IsSelected: true })
        {
            ComposerTarget = "@all";
            ComposerTargetSummary = "@全体";
            return;
        }

        var selectedChips = RecipientChips
            .Where(c => !string.Equals(c.Id, "@all", StringComparison.OrdinalIgnoreCase) && c.IsSelected)
            .ToList();

        if (selectedChips.Count == 0)
        {
            ComposerTarget = "@all";
            ComposerTargetSummary = "@全体";
            return;
        }

        ComposerTarget = string.Join(",", selectedChips.Select(c => c.Id));
        ComposerTargetSummary = string.Join(", ", selectedChips.Select(c => c.Label));
    }

    private List<string> GetSelectedRecipientIds()
    {
        var allChip = RecipientChips.FirstOrDefault(c => string.Equals(c.Id, "@all", StringComparison.OrdinalIgnoreCase));
        if (allChip is { IsSelected: true })
        {
            return ["@all"];
        }

        var selected = RecipientChips
            .Where(c => !string.Equals(c.Id, "@all", StringComparison.OrdinalIgnoreCase) && c.IsSelected)
            .Select(c => c.Id)
            .ToList();

        return selected.Count > 0 ? selected : ["@all"];
    }

    [RelayCommand]
    public void LoadSamplePreview()
    {
        IsShowingOfflineMock = true;
        ConnectionWarning = "当前为前端样本预览（不影响后台真实账本；点右上角刷新恢复真实数据）";
        PopulateFromLists(
            MockDataService.CreateOfflineSampleAgents(),
            [],
            [],
            MockDataService.CreateOfflineSampleMessages(),
            [],
            []);
        ScrollChatToEndRequested?.Invoke();
    }

    [RelayCommand]
    public void OpenSelectedFileExternal()
    {
        var path = SelectedFileInboxItem?.FilePath;
        if (string.IsNullOrWhiteSpace(path) || !File.Exists(path)) return;
        try
        {
            System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo
            {
                FileName = path,
                UseShellExecute = true
            });
        }
        catch
        {
            // Ignore shell open error
        }
    }

    [RelayCommand]
    public void OpenSelectedFileFolder()
    {
        var path = SelectedFileInboxItem?.FilePath;
        if (string.IsNullOrWhiteSpace(path) || !File.Exists(path)) return;
        try
        {
            System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo
            {
                FileName = "explorer.exe",
                Arguments = $"/select,\"{path}\"",
                UseShellExecute = true
            });
        }
        catch
        {
            // Ignore shell open error
        }
    }

    [RelayCommand]
    public void SwitchChannel(string channel) => ActiveChannel = channel;

    [RelayCommand]
    public void ClearMemberFilter() => FilterMemberId = null;

    [RelayCommand]
    public void FilterByMember(string? memberId)
    {
        FilterMemberId = string.Equals(FilterMemberId, memberId, StringComparison.OrdinalIgnoreCase) ? null : memberId;
    }

    [RelayCommand]
    public void ShowMemberDrawer() => RightDrawerMode = "members";

    [RelayCommand]
    public void OpenMessageInThread(OfficeMessageVm? msg)
    {
        if (msg is null) return;
        ThreadTitle = $"{msg.SenderName} → {msg.TargetsText}";
        ThreadSubtitle = $"{msg.TimeText} · seq #{msg.Seq}";
        ThreadMarkdown = msg.FullText;
        IsRightPaneVisible = true;
        RightDrawerMode = "thread";
        ThreadMarkdownChanged?.Invoke(ThreadMarkdown);
    }

    [RelayCommand]
    public void OpenDocPath(string? path)
    {
        if (string.IsNullOrWhiteSpace(path)) return;
        string content;
        if (File.Exists(path))
        {
            try
            {
                content = File.ReadAllText(path);
            }
            catch (Exception ex)
            {
                content = $"读取文件失败：{ex.Message}\n\n路径：`{path}`";
            }
        }
        else
        {
            content = $"本地磁盘暂无此文件：`{path}`";
        }

        ThreadTitle = Path.GetFileName(path);
        ThreadSubtitle = path;
        ThreadMarkdown = content;
        IsRightPaneVisible = true;
        RightDrawerMode = "thread";
        ThreadMarkdownChanged?.Invoke(ThreadMarkdown);
    }

    [RelayCommand]
    public void OpenImageLightbox(string? path)
    {
        if (!string.IsNullOrWhiteSpace(path))
        {
            LightboxImagePath = path;
        }
    }

    [RelayCommand]
    public void CloseImageLightbox() => LightboxImagePath = null;

    [RelayCommand]
    public void PrevFeedDate()
    {
        if (ShowAllDates)
        {
            ShowAllDates = false;
            SelectedFeedDate = DateTime.Today.AddDays(-1);
        }
        else
        {
            SelectedFeedDate = SelectedFeedDate.AddDays(-1);
        }
    }

    [RelayCommand]
    public void NextFeedDate()
    {
        if (CanGoNextFeedDate)
        {
            SelectedFeedDate = SelectedFeedDate.AddDays(1);
        }
    }

    [RelayCommand]
    public void SelectTodayFeedDate()
    {
        ShowAllDates = false;
        SelectedFeedDate = DateTime.Today;
    }

    [RelayCommand]
    public void ToggleAllFeedDates()
    {
        if (ShowAllDates)
        {
            ShowAllDates = false;
            SelectedFeedDate = DateTime.Today;
        }
        else
        {
            ShowAllDates = true;
        }
    }

    private void RolloverFeedDateIfCrossedMidnight()
    {
        var today = DateTime.Today;
        if (today == _lastAutoToday) return;
        var wasOnPrevToday = !ShowAllDates && SelectedFeedDate.Date == _lastAutoToday;
        _lastAutoToday = today;
        if (wasOnPrevToday)
        {
            SelectedFeedDate = today;
        }
    }

    [RelayCommand]
    public async Task RefreshAllAsync()
    {
        RolloverFeedDateIfCrossedMidnight();
        var statusTask = _control.GetStatusAsync();
        var agentsTask = _control.GetAgentsAsync();
        var bindingsTask = _control.GetBindingsAsync();
        var membersTask = _office.GetMembersAsync();
        var msgTask = _office.ReadMessagesAsync(200, FilterMemberId, ActiveFeedDateParam);
        var taskListTask = _office.ListTasksAsync();
        var alertsTask = _office.ReadAlertsAsync();

        await Task.WhenAll(statusTask, agentsTask, bindingsTask, membersTask, msgTask, taskListTask, alertsTask);

        if (statusTask.Result.Ok && statusTask.Result.Data is not null)
        {
            var st = statusTask.Result.Data;
            IsDockServiceHealthy = st.AllReady;
            DockServiceSummary = st.AllReady
                ? $"办公室 :{st.Services.Office.Port} · 记忆库 :{st.Services.Memory.Port}"
                : $"办:{st.Services.Office.Phase} · 记:{st.Services.Memory.Phase}";
        }
        else
        {
            IsDockServiceHealthy = false;
            DockServiceSummary = "后端未连接";
        }

        var controlOk = agentsTask.Result.Ok;
        var officeOk = membersTask.Result.Ok || msgTask.Result.Ok;

        if (!controlOk && !officeOk && _config.Current.UseMockFallbackWhenOffline)
        {
            IsShowingOfflineMock = true;
            ConnectionWarning = "后端正在拉起或尚未就绪，当前展示离线预览样本（就绪后自动刷新，或前往「终端与日志」查看）";
            PopulateFromLists(
                MockDataService.CreateOfflineSampleAgents(),
                [],
                [],
                MockDataService.CreateOfflineSampleMessages(),
                [],
                []);
            return;
        }

        IsShowingOfflineMock = false;
        var warns = new List<string>();
        if (!controlOk) warns.Add($"控制面未连接（{agentsTask.Result.Error}）");
        if (!officeOk) warns.Add($"办公室未连接（{membersTask.Result.Error ?? msgTask.Result.Error}）");
        ConnectionWarning = string.Join("  |  ", warns);

        PopulateFromLists(
            agentsTask.Result.Data?.Agents ?? [],
            bindingsTask.Result.Data?.Bindings ?? [],
            membersTask.Result.Data?.Members ?? [],
            msgTask.Result.Data?.Messages ?? [],
            taskListTask.Result.Data?.Tasks ?? [],
            alertsTask.Result.Data?.Alerts ?? []);
    }

    private async Task RefreshMessagesOnlyAsync()
    {
        RolloverFeedDateIfCrossedMidnight();
        var msgRes = await _office.ReadMessagesAsync(200, FilterMemberId, ActiveFeedDateParam);
        if (!msgRes.Ok || msgRes.Data is null) return;
        BuildFeedAndInbox(msgRes.Data.Messages);
    }

    private void PopulateFromLists(
        List<AgentRecord> controlAgents,
        List<BindingRecord> bindings,
        List<OfficeMember> officeMembers,
        List<OfficeMessage> rawMessages,
        List<OfficeTask> tasks,
        List<OfficeAlert> alerts)
    {
        var bindingMap = bindings
            .Where(b => b.Purpose == "office")
            .ToDictionary(b => b.AgentId, StringComparer.OrdinalIgnoreCase);

        var officeMap = officeMembers.ToDictionary(m => m.Id, StringComparer.OrdinalIgnoreCase);
        var controlMap = controlAgents.ToDictionary(a => a.Id, StringComparer.OrdinalIgnoreCase);

        var mergedIds = new List<string>();
        foreach (var a in controlAgents)
            if (!mergedIds.Contains(a.Id, StringComparer.OrdinalIgnoreCase)) mergedIds.Add(a.Id);
        foreach (var m in officeMembers)
            if (!mergedIds.Contains(m.Id, StringComparer.OrdinalIgnoreCase)) mergedIds.Add(m.Id);

        var cards = new List<OfficeMemberCardVm>();
        foreach (var id in mergedIds)
        {
            controlMap.TryGetValue(id, out var ca);
            officeMap.TryGetValue(id, out var om);
            bindingMap.TryGetValue(id, out var bind);

            var localNick = _profiles.GetLocalNick(id);
            var rawNick = !string.IsNullOrWhiteSpace(localNick) ? localNick!
                : string.Equals(id, "boss", StringComparison.OrdinalIgnoreCase) ? string.Empty
                : (!string.IsNullOrWhiteSpace(ca?.Nick) ? ca!.Nick!
                    : !string.IsNullOrWhiteSpace(om?.Nick) ? om!.Nick!
                    : string.Empty);

            var display = !string.IsNullOrWhiteSpace(rawNick) ? rawNick
                : id == "boss" ? "用户 (你)" : id;

            var model = !string.IsNullOrWhiteSpace(om?.Model) ? om!.Model! : ca?.Model ?? string.Empty;
            var host = !string.IsNullOrWhiteSpace(om?.Host) ? om!.Host!
                : (ca?.Hosts is { Count: > 0 } ? ca.Hosts.Keys.First() : string.Empty);
            var avatarImg = _profiles.ResolveAvatarImage(_profiles.GetAvatarBase64(id), om?.Icon);

            cards.Add(new OfficeMemberCardVm
            {
                Id = id,
                RawNick = rawNick,
                DisplayName = display,
                AvatarImage = avatarImg,
                AccentHex = ResolveAccentHex(id),
                Model = model,
                Presence = om?.Presence ?? (ca is not null ? "registered" : "offline"),
                AliveViaMcp = om?.AliveViaMcp ?? false,
                Busy = om?.Busy ?? string.Empty,
                HostEndpoint = host,
                OfficeBinding = bind
            });
        }

        // Order: online/aliveViaMcp non-boss -> offline non-boss -> boss
        cards = cards
            .OrderBy(c => c.IsBoss ? 2 : (c.IsReachableOnline ? 0 : 1))
            .ThenBy(c => c.DisplayName, StringComparer.OrdinalIgnoreCase)
            .ToList();

        var previousId = SelectedMember?.Id;
        AllMembers = new ObservableCollection<OfficeMemberCardVm>(cards);
        ApplyMemberFilter();

        if (!string.IsNullOrWhiteSpace(_nav.RequestedOfficeMemberId))
        {
            previousId = _nav.RequestedOfficeMemberId;
            _nav.RequestedOfficeMemberId = null;
        }
        if (!string.IsNullOrWhiteSpace(previousId))
        {
            SelectedMember = AllMembers.FirstOrDefault(c => string.Equals(c.Id, previousId, StringComparison.OrdinalIgnoreCase));
        }
        SelectedMember ??= VisibleMembers.FirstOrDefault(c => !c.IsBoss) ?? VisibleMembers.FirstOrDefault();

        var prevSelectedIds = RecipientChips
            .Where(c => !string.Equals(c.Id, "@all", StringComparison.OrdinalIgnoreCase) && c.IsSelected)
            .Select(c => c.Id)
            .ToHashSet(StringComparer.OrdinalIgnoreCase);

        var targets = new List<string> { "@all" };
        targets.AddRange(cards.Where(c => !c.IsBoss).Select(c => c.Id));
        RecipientTargets = targets;
        OnPropertyChanged(nameof(RecipientTargets));

        var chips = new ObservableCollection<RecipientChipVm>
        {
            new("@all", "@全体", "@all", "@all · 全体成员")
        };
        foreach (var card in cards.Where(c => !c.IsBoss))
        {
            var hasNick = !string.IsNullOrWhiteSpace(card.RawNick);
            var label = hasNick ? $"@{card.RawNick}" : $"@{card.Id}";
            var subLabel = hasNick ? card.Id : string.Empty;
            chips.Add(new RecipientChipVm(card.Id, label, subLabel, $"@{card.Id}")
            {
                IsSelected = prevSelectedIds.Contains(card.Id)
            });
        }
        var anyMemberStillSelected = chips.Any(c => !string.Equals(c.Id, "@all", StringComparison.OrdinalIgnoreCase) && c.IsSelected);
        chips[0].IsSelected = !anyMemberStillSelected;
        RecipientChips = chips;
        OnPropertyChanged(nameof(RecipientChips));
        SyncComposerTargetSummary();

        Tasks = new ObservableCollection<OfficeTask>(tasks);
        Alerts = new ObservableCollection<OfficeAlert>(alerts);
        BuildFeedAndInbox(rawMessages);
    }

    private void ApplyMemberFilter()
    {
        var list = HideOfflineMembers
            ? AllMembers.Where(m => m.IsReachableOnline || m.HasBinding || m.IsBoss).ToList()
            : AllMembers.ToList();
        VisibleMembers = new ObservableCollection<OfficeMemberCardVm>(list);
        var onlineCount = list.Count(m => m.IsReachableOnline);
        MembersHeaderText = $"成员 — 在线 {onlineCount} / 共 {list.Count}";
    }

    private void BuildFeedAndInbox(List<OfficeMessage> rawMessages)
    {
        _lastRawMessages = rawMessages;
        var nameLookup = AllMembers.ToDictionary(m => m.Id, m => m.DisplayName, StringComparer.OrdinalIgnoreCase);
        var avatarLookup = AllMembers.ToDictionary(m => m.Id, m => m.AvatarImage, StringComparer.OrdinalIgnoreCase);
        var repoRoot = _config.Current.RepoRoot;
        var feed = new List<OfficeMessageVm>();
        var inbox = new List<FileInboxItem>();

        string? prevSource = null;
        string? prevTime = null;

        foreach (var m in rawMessages)
        {
            var rawText = MessageEnricher.ExtractText(m);
            var timeText = MessageEnricher.ExtractTimeText(m);
            var (isLong, preview, headings, totalLines) = MessageEnricher.Summarize(rawText);
            var (docs, imgs) = MessageEnricher.ExtractAttachments(rawText, repoRoot);

            var senderName = nameLookup.TryGetValue(m.Source, out var sn) ? sn : (m.Source == "boss" ? "用户 (你)" : m.Source);
            var targets = m.To is { Count: > 0 }
                ? string.Join(", ", m.To.Select(t => nameLookup.TryGetValue(t, out var tn) ? $"@{tn}" : (t.StartsWith('@') ? t : $"@{t}")))
                : "@all";

            var typeBadge = m.Type switch
            {
                "task.assign" => "派发任务",
                "task.ack" => "已接单",
                "task.deliver" => "提交交付",
                "task.status" => "进度更新",
                "chat.message" => string.Empty,
                _ => m.Type
            };

            var showHeader = !string.Equals(prevSource, m.Source, StringComparison.OrdinalIgnoreCase)
                             || !string.Equals(prevTime, timeText, StringComparison.Ordinal)
                             || !string.IsNullOrWhiteSpace(typeBadge);

            feed.Add(new OfficeMessageVm
            {
                Seq = m.Seq,
                Id = m.Id,
                Source = m.Source,
                SenderName = senderName,
                AvatarImage = avatarLookup.TryGetValue(m.Source, out var av) ? av : null,
                AccentHex = ResolveAccentHex(m.Source),
                TargetsText = targets,
                TypeBadge = typeBadge,
                TimeText = timeText,
                ShowHeader = showHeader,
                IsLong = isLong,
                PreviewText = preview,
                FullText = rawText,
                TotalLines = totalLines,
                Headings = headings,
                DocPaths = docs,
                ImagePaths = imgs
            });

            foreach (var docPath in docs)
            {
                inbox.Add(new FileInboxItem
                {
                    Id = $"{m.Id}:{docPath}",
                    FileName = Path.GetFileName(docPath),
                    FilePath = docPath,
                    SenderId = m.Source,
                    SenderName = senderName,
                    TargetsText = targets,
                    TimeText = timeText,
                    Summary = preview,
                    ExistsOnDisk = File.Exists(docPath),
                    IsImage = false,
                    MessageSeq = m.Seq
                });
            }

            if (isLong && docs.Count == 0)
            {
                var fallbackTitle = headings.FirstOrDefault() ?? $"{senderName} 的长消息 (#{m.Seq})";
                inbox.Add(new FileInboxItem
                {
                    Id = $"msgdoc:{m.Id}",
                    FileName = fallbackTitle,
                    FilePath = $"[群聊长文 #{m.Seq}]",
                    SenderId = m.Source,
                    SenderName = senderName,
                    TargetsText = targets,
                    TimeText = timeText,
                    Summary = preview,
                    InlineContent = rawText,
                    ExistsOnDisk = false,
                    IsImage = false,
                    MessageSeq = m.Seq
                });
            }

            prevSource = m.Source;
            prevTime = timeText;
        }

        var visibleFeed = OnlyShowLongCards ? feed.Where(f => f.IsLong || f.HasDocs || f.HasImages).ToList() : feed;
        if (visibleFeed.Count > VisibleMessageLimit)
        {
            HiddenOlderMessageCount = visibleFeed.Count - VisibleMessageLimit;
            visibleFeed = visibleFeed.Skip(HiddenOlderMessageCount).ToList();
        }
        else
        {
            HiddenOlderMessageCount = 0;
        }
        Messages = new ObservableCollection<OfficeMessageVm>(visibleFeed);
        var sortedInbox = inbox.OrderByDescending(i => i.MessageSeq).ToList();
        FileInboxItems = new ObservableCollection<FileInboxItem>(sortedInbox);
        if (SelectedFileInboxItem is null && sortedInbox.Count > 0)
        {
            SelectedFileInboxItem = sortedInbox[0];
        }
    }

    private async Task LoadSessionsForSelectedMemberAsync(OfficeMemberCardVm? member)
    {
        _memberSelectCts?.Cancel();
        _memberSelectCts = new CancellationTokenSource();
        var ct = _memberSelectCts.Token;

        AvailableSessions.Clear();
        SelectedSessionToBind = null;

        if (member is null || member.IsBoss) return;

        var res = await _control.GetSessionsAsync(member.Id, ct);
        if (ct.IsCancellationRequested) return;

        if (res.Ok && res.Data is not null)
        {
            AvailableSessions = new ObservableCollection<SessionRecord>(res.Data.Sessions);
            if (member.OfficeBinding is not null)
            {
                SelectedSessionToBind = AvailableSessions.FirstOrDefault(s => s.SessionId == member.OfficeBinding.SessionId);
            }
            SelectedSessionToBind ??= AvailableSessions.FirstOrDefault();
        }
    }

    [RelayCommand]
    public async Task BindSelectedMemberAsync()
    {
        if (SelectedMember is null || SelectedMember.IsBoss) return;
        var sessionId = !string.IsNullOrWhiteSpace(ManualSessionId)
            ? ManualSessionId.Trim()
            : SelectedSessionToBind?.SessionId ?? string.Empty;

        if (string.IsNullOrWhiteSpace(sessionId))
        {
            BindingFeedback = "请先从下拉框选择一个已登记会话（或输入会话 ID）。";
            return;
        }

        var expectedVer = HasBindingConflict && ConflictCurrentBinding is not null
            ? ConflictCurrentBinding.Version
            : SelectedMember.OfficeBinding?.Version;

        var workspace = SelectedSessionToBind?.Workspace ?? SelectedMember.OfficeBinding?.Workspace ?? _config.Current.RepoRoot;
        var host = !string.IsNullOrWhiteSpace(SelectedSessionToBind?.Host)
            ? SelectedSessionToBind!.Host
            : !string.IsNullOrWhiteSpace(SelectedMember.OfficeBinding?.Host)
                ? SelectedMember.OfficeBinding!.Host
                : SelectedMember.HostEndpoint;

        var res = await _control.BindSessionAsync(SelectedMember.Id, "office", sessionId, workspace, host, expectedVer);

        if (res.Ok && res.Data?.Binding is not null)
        {
            HasBindingConflict = false;
            ConflictCurrentBinding = null;
            BindingFeedback = $"已绑定到 {sessionId} (v{res.Data.Binding.Version})";
            await RefreshAllAsync();
        }
        else if (res.StatusCode == 409 && res.ConflictBody?.Current is not null)
        {
            // Preserve the user's selected/typed sessionId and show current backend binding!
            HasBindingConflict = true;
            ConflictCurrentBinding = res.ConflictBody.Current;
            BindingFeedback = $"版本冲突 (409)：当前后端已被改为 {res.ConflictBody.Current.SessionId} (v{res.ConflictBody.Current.Version})。你可以再次点绑定以最新版本号覆盖，或放弃并刷新。";
        }
        else
        {
            BindingFeedback = $"绑定失败：{res.Error}";
        }
    }

    [RelayCommand]
    public async Task DiscardConflictAndRefreshAsync()
    {
        HasBindingConflict = false;
        ConflictCurrentBinding = null;
        BindingFeedback = "已放弃冲突草稿并同步后端最新状态。";
        await RefreshAllAsync();
    }

    [RelayCommand]
    public async Task UnbindSelectedMemberAsync()
    {
        if (SelectedMember is null || SelectedMember.IsBoss) return;
        var expectedVer = SelectedMember.OfficeBinding?.Version;
        var res = await _control.UnbindSessionAsync(SelectedMember.Id, "office", expectedVer);
        if (res.Ok)
        {
            HasBindingConflict = false;
            ConflictCurrentBinding = null;
            ManualSessionId = string.Empty;
            BindingFeedback = res.Data?.Cleared == true ? "已解除办公会话绑定。" : "当前本来就没有办公绑定。";
            await RefreshAllAsync();
        }
        else
        {
            BindingFeedback = $"解除失败：{res.Error}";
        }
    }

    private static readonly HashSet<string> SupportedImageExts = new(StringComparer.OrdinalIgnoreCase)
    {
        ".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp"
    };

    private string ResolveAttachmentDir()
    {
        var dataRoot = _config.Current.DataRoot;
        if (string.IsNullOrWhiteSpace(dataRoot))
        {
            var repo = string.IsNullOrWhiteSpace(_config.Current.RepoRoot)
                ? AppContext.BaseDirectory
                : _config.Current.RepoRoot;
            dataRoot = Path.Combine(repo, "data");
        }
        var dir = Path.Combine(dataRoot, "office", "attachments");
        Directory.CreateDirectory(dir);
        return dir;
    }

    public bool AddPendingFile(string sourcePath)
    {
        try
        {
            if (string.IsNullOrWhiteSpace(sourcePath) || !File.Exists(sourcePath)) return false;
            var dir = ResolveAttachmentDir();
            var origName = Path.GetFileName(sourcePath);
            var safeName = string.IsNullOrWhiteSpace(origName) ? "file" : origName;
            var stamp = DateTime.Now.ToString("yyyyMMdd-HHmmss");
            var shortId = Guid.NewGuid().ToString("N")[..4];
            var destPath = Path.Combine(dir, $"{stamp}-{shortId}-{safeName}");
            File.Copy(sourcePath, destPath, overwrite: true);

            var ext = Path.GetExtension(destPath);
            PendingAttachments.Add(new PendingAttachmentVm
            {
                FileName = safeName,
                FilePath = destPath,
                IsImage = SupportedImageExts.Contains(ext)
            });
            OnPropertyChanged(nameof(HasPendingAttachments));
            return true;
        }
        catch (Exception ex)
        {
            SendReceiptBanner = $"添加附件失败：{ex.Message}";
            return false;
        }
    }

    public bool AddPendingClipboardImage(BitmapSource image)
    {
        try
        {
            var dir = ResolveAttachmentDir();
            var stamp = DateTime.Now.ToString("yyyyMMdd-HHmmss");
            var shortId = Guid.NewGuid().ToString("N")[..4];
            var fileName = $"clipboard-{stamp}-{shortId}.png";
            var destPath = Path.Combine(dir, fileName);

            var encoder = new PngBitmapEncoder();
            encoder.Frames.Add(BitmapFrame.Create(image));
            using (var fs = File.Create(destPath))
            {
                encoder.Save(fs);
            }

            PendingAttachments.Add(new PendingAttachmentVm
            {
                FileName = fileName,
                FilePath = destPath,
                IsImage = true
            });
            OnPropertyChanged(nameof(HasPendingAttachments));
            return true;
        }
        catch (Exception ex)
        {
            SendReceiptBanner = $"粘贴图片失败：{ex.Message}";
            return false;
        }
    }

    [RelayCommand]
    public void RemovePendingAttachment(PendingAttachmentVm? item)
    {
        if (item is null) return;
        if (PendingAttachments.Remove(item))
        {
            OnPropertyChanged(nameof(HasPendingAttachments));
        }
    }

    [RelayCommand]
    public async Task SendMessageAsync()
    {
        var typedText = ComposerText.Trim();
        var attachments = PendingAttachments.ToList();
        if (string.IsNullOrWhiteSpace(typedText) && attachments.Count == 0) return;

        var attachmentLines = attachments.Select(a => a.FilePath).ToList();
        var text = string.IsNullOrWhiteSpace(typedText)
            ? string.Join("\n", attachmentLines)
            : (attachmentLines.Count > 0 ? $"{typedText}\n{string.Join("\n", attachmentLines)}" : typedText);

        ApiCallResult<SendMessageResult> res;
        var selectedTargets = GetSelectedRecipientIds();
        var replyToId = ReplyingToMessage?.Id;
        var rawInput = ComposerText;
        var rawTitle = TaskTitleInput;

        if (IsTaskMode)
        {
            string target;
            if (selectedTargets.Count == 1 && !string.Equals(selectedTargets[0], "@all", StringComparison.OrdinalIgnoreCase))
            {
                target = selectedTargets[0];
            }
            else if (selectedTargets.Count == 1 && string.Equals(selectedTargets[0], "@all", StringComparison.OrdinalIgnoreCase))
            {
                target = SelectedMember is { IsBoss: false } ? SelectedMember.Id : string.Empty;
            }
            else
            {
                SendReceiptBanner = "派发任务只能指定单个在线成员，请只保留 1 个收件人。";
                return;
            }

            if (string.IsNullOrWhiteSpace(target))
            {
                SendReceiptBanner = "派发任务必须指定单个在线成员（不能对 @all 派单）。";
                return;
            }
            var targetCard = AllMembers.FirstOrDefault(m => string.Equals(m.Id, target, StringComparison.OrdinalIgnoreCase));
            if (targetCard is not null && !targetCard.IsReachableOnline)
            {
                SendReceiptBanner = $"成员「{targetCard.DisplayName}」当前不在线，后端禁止派发任务（可改为普通聊天消息）。";
                return;
            }

            ComposerText = string.Empty;
            TaskTitleInput = string.Empty;
            ReplyingToMessage = null;
            PendingAttachments.Clear();
            OnPropertyChanged(nameof(HasPendingAttachments));
            SendReceiptBanner = "派发中...";

            var title = string.IsNullOrWhiteSpace(rawTitle) ? text.Split('\n')[0] : rawTitle.Trim();
            res = await _office.SendTaskAssignAsync(title, target, text, TaskTimeoutMinutes);
        }
        else
        {
            ComposerText = string.Empty;
            TaskTitleInput = string.Empty;
            ReplyingToMessage = null;
            PendingAttachments.Clear();
            OnPropertyChanged(nameof(HasPendingAttachments));
            SendReceiptBanner = "发送中...";

            var bossCard = AllMembers.FirstOrDefault(m => m.IsBoss);
            var targetLabels = selectedTargets.Contains("@all", StringComparer.OrdinalIgnoreCase)
                ? "@all"
                : string.Join(", ", selectedTargets.Select(id =>
                {
                    var card = AllMembers.FirstOrDefault(m => string.Equals(m.Id, id, StringComparison.OrdinalIgnoreCase));
                    return card is not null ? $"@{card.DisplayName}" : $"@{id}";
                }));
            var (isLong, preview, headings, totalLines) = MessageEnricher.Summarize(text);
            var (docs, imgs) = MessageEnricher.ExtractAttachments(text, _config.Current.RepoRoot);
            Messages.Add(new OfficeMessageVm
            {
                Seq = 0,
                Id = $"pending-{Guid.NewGuid():N}",
                Source = "boss",
                SenderName = bossCard?.DisplayName ?? "用户 (你)",
                AvatarImage = bossCard?.AvatarImage,
                AccentHex = ResolveAccentHex("boss"),
                TargetsText = targetLabels,
                TimeText = DateTime.Now.ToString("HH:mm"),
                ShowHeader = true,
                IsLong = isLong,
                PreviewText = preview,
                FullText = text,
                TotalLines = totalLines,
                Headings = headings,
                DocPaths = docs,
                ImagePaths = imgs
            });
            ScrollChatToEndRequested?.Invoke();

            res = await _office.SendChatMessageAsync(selectedTargets, text, replyToId);
        }

        if (res.Ok)
        {
            SendReceiptBanner = FormatReceipt(res.Data);
            if (!IsViewingToday)
            {
                ShowAllDates = false;
                SelectedFeedDate = DateTime.Today;
            }
            else
            {
                await RefreshMessagesOnlyAsync();
            }
            ScrollChatToEndRequested?.Invoke();
        }
        else
        {
            SendReceiptBanner = $"发送失败：{res.Error}";
        }
    }

    [RelayCommand]
    public void LoadMoreMessages()
    {
        VisibleMessageLimit += 15;
        if (_lastRawMessages.Count > 0)
        {
            BuildFeedAndInbox(_lastRawMessages);
        }
    }

    [RelayCommand]
    public async Task PinchDoubaoAsync()
    {
        var line = PinchLines[_pinchCursor % PinchLines.Length];
        _pinchCursor++;
        var target = AllMembers.FirstOrDefault(m =>
            m.Id.Contains("doubao", StringComparison.OrdinalIgnoreCase) ||
            m.DisplayName.Contains("豆包", StringComparison.OrdinalIgnoreCase))?.Id ?? "@all";

        var res = await _office.SendChatMessageAsync([target], line);
        SendReceiptBanner = res.Ok
            ? $"🤏 已发掐豆馅消息：{FormatReceipt(res.Data)}"
            : $"掐豆馅失败：{res.Error}";
        if (res.Ok)
        {
            await RefreshMessagesOnlyAsync();
        }
    }

    [RelayCommand]
    public void JumpToMemberPermanentLayer()
    {
        if (SelectedMember is null || SelectedMember.IsBoss) return;
        _nav.NavigateToAgentMemory(SelectedMember.Id, typeof(MemoryPage));
    }

    [RelayCommand]
    public void JumpToMemberEmotion()
    {
        if (SelectedMember is null || SelectedMember.IsBoss) return;
        _nav.NavigateToAgentEmotion(SelectedMember.Id, typeof(EmotionPage));
    }

    private void UpdateChannelHeader()
    {
        var filterSuffix = string.IsNullOrWhiteSpace(FilterMemberId) ? string.Empty : $" · 只看 {FilterMemberId}";
        ChannelTitle = ActiveChannel switch
        {
            "files" => "# 文件收件箱" + filterSuffix,
            "tasks" => "# 任务动态" + filterSuffix,
            "alerts" => "# 告警与通知" + filterSuffix,
            _ => "# 全部动态" + filterSuffix
        };
        ChannelSubtitle = ActiveChannel switch
        {
            "files" => "自动聚合消息里互丢的 .md 文档与长文报告，点击直接排版阅读",
            "tasks" => "兼容 4.0 办公任务板协议（平时收起不打扰群聊）",
            "alerts" => "超时、唤醒未达等办公通知记录",
            _ => "Discord 紧凑群聊流 · 同人消息合并 · 长文自动折叠为摘要卡片"
        };
    }

    private static string LoadInboxDocumentContent(FileInboxItem item)
    {
        if (!string.IsNullOrWhiteSpace(item.InlineContent))
        {
            return item.InlineContent;
        }
        if (File.Exists(item.FilePath))
        {
            try
            {
                return File.ReadAllText(item.FilePath);
            }
            catch (Exception ex)
            {
                return $"读取文件失败：{ex.Message}";
            }
        }
        return $"文件尚未在本地找到：`{item.FilePath}`\n\n消息摘要：\n{item.Summary}";
    }

    private static string FormatReceipt(SendMessageResult? r)
    {
        if (r is null) return "已入账";
        var d = r.Delivered?.Count ?? 0;
        var s = r.Silent?.Count ?? 0;
        var k = r.Skipped?.Count ?? 0;
        return $"已入账（绿·送达 {d} / 黄·待投 {s} / 灰·跳过 {k}）";
    }

    private static string ResolveAccentHex(string id)
    {
        if (id.Contains("fish", StringComparison.OrdinalIgnoreCase)) return "#3BA55C";
        if (id.Contains("codex", StringComparison.OrdinalIgnoreCase) || id.Contains("gpt", StringComparison.OrdinalIgnoreCase)) return "#5865F2";
        if (id.Contains("antigravity", StringComparison.OrdinalIgnoreCase) || id.Contains("gemini", StringComparison.OrdinalIgnoreCase)) return "#EB459E";
        if (id.Contains("doubao", StringComparison.OrdinalIgnoreCase)) return "#FAA61A";
        if (id.Equals("boss", StringComparison.OrdinalIgnoreCase)) return "#00AFF4";
        return "#949BA4";
    }
}
