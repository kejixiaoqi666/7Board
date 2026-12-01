export type Locale = 'zh-CN' | 'zh-TW' | 'en-US' | 'fa-IR' | 'ja-JP' | 'vi-VN' | 'ko-KR' | 'ru-RU'

export type Copy = {
  login: string; loginRequired: string; register: string; forget: string; email: string; password: string; confirmPassword: string
  inviteCode: string; emailCode: string; sendCode: string; resendIn: string; signIn: string; signUp: string
  resetPassword: string; backLogin: string; forgotPassword: string; noAccount: string; hasAccount: string
  terms: string; termsLink: string; privacyLink: string; language: string; loading: string; retry: string
  configError: string; unknownRoute: string; dashboard: string; dashboardBoundary: string; logout: string
  emailRequired: string; passwordRequired: string; passwordLength: string; passwordMismatch: string; codeRequired: string
  codeInvalid: string; inviteRequired: string; emailSent: string; captchaBlocked: string; externalPending: string
  loginFailed: string; registerFailed: string; resetFailed: string
  required: string; optional: string; resetSuccess: string; termsRequired: string; termsAfter: string
}

/**
 * 文案来源边界（不把自有提示冒称为上游文案）：
 * - 登录相关已公开文案（signIn/signUp/forget/email/…/loginFailed/termsRequired 等）来自
 *   frontends/user/src/upstream-account-copy.json 的 locale 值，本文件仅做 key 映射。
 * - login/loginRequired 两键在上游字典全部为 null，上游实际使用该字符串原文（'登录页'/'请输入用户名和密码'），
 *   故全 locale 保留原文回退，不自作改动。
 * - loading/retry/configError/unknownRoute/dashboard/dashboardBoundary/passwordLength/codeRequired/
 *   codeInvalid/inviteRequired/captchaBlocked/externalPending/noAccount/hasAccount/privacyLink/language
 *   为本仓库自有维护文案，非上游文案。
 */

/** 固定条款整句（来自 upstream-account-copy.json 的锚点文案，仅作为 termsPartsFor 的解析来源，不用于渲染）。 */
const termsTemplates: Record<Locale, string> = {
  'zh-CN': '我已阅读并同意 <a target="_blank" href="{url}">服务条款</a>',
  'zh-TW': '我已閱讀並同意 <a target="_blank" href="{url}">服務條款</a>',
  'en-US': 'I have read and agree to the <a target="_blank" href="{url}">terms of service</a>',
  'fa-IR': "من <a target='_blank' href='{url}'>شرایط خدمات</a> را خوانده‌ام و با آن موافقم",
  'ja-JP': "<a target='_blank' href='{url}'>ご利用規約</a>に同意します",
  'vi-VN': "Tôi đã đọc và đồng ý <a target='_blank' href='{url}'>điều khoản dịch vụ</a>",
  'ko-KR': "을 읽었으며 이에 동의합니다 <a target='_blank' href='{url}'>서비스 약관</a>",
  'ru-RU': 'Я прочитал и согласен с <a target="_blank" href="{url}">условиями использования</a>',
}

export type TermsParts = { before: string; link: string; after: string }

/**
 * 从固定条款整句解析唯一 <a target="_blank" href="{url}"> 标签（单/双引号均可），
 * 返回纯文本三段：before（链接前）、link（链接文字）、after（链接后），保留原文空白顺序。
 * 整句中链接标签不存在或不止一个时抛错，不做静默回退。
 */
const termsAnchorPattern = /^([\s\S]*?)<a\s+target=(["'])\s*_blank\s*\2\s+href=(["'])\{url\}\3\s*>([\s\S]*?)<\/a>([\s\S]*)$/

export function termsPartsFor(locale: Locale): TermsParts {
  const sentence = termsTemplates[locale]
  const match = termsAnchorPattern.exec(sentence)
  if (!match) {
    throw new Error(
      `termsPartsFor("${locale}"): 条款整句不包含目标 <a target="_blank" href="{url}"> 标签: ${JSON.stringify(sentence)}`,
    )
  }
  const before = match[1]
  const link = match[4]
  const after = match[5]
  if ([before, link, after].some((part) => part.includes('<a') || part.includes('</a>'))) {
    throw new Error(
      `termsPartsFor("${locale}"): 条款整句存在多个链接标签，无法解析唯一 <a>: ${JSON.stringify(sentence)}`,
    )
  }
  return { before, link, after }
}

/** 由条款解析结果生成 Copy 中的 terms/termsLink/termsAfter。 */
const termsCopy = (locale: Locale): Pick<Copy, 'terms' | 'termsLink' | 'termsAfter'> => {
  const parts = termsPartsFor(locale)
  return { terms: parts.before + parts.link + parts.after, termsLink: parts.link, termsAfter: parts.after }
}

const copies: Record<Locale, Copy> = {
  'zh-CN': {
    login: '登录页', loginRequired: '请输入用户名和密码', register: '注册', forget: '忘记密码', email: '邮箱', password: '密码', confirmPassword: '再次输入密码',
    inviteCode: '邀请码', emailCode: '邮箱验证码', sendCode: '发送', resendIn: '{second}秒后可重新发送', signIn: '登入', signUp: '注册',
    resetPassword: '重置密码', backLogin: '返回登入', forgotPassword: '忘记密码', noAccount: '还没有账户？', hasAccount: '已有账户？',
    ...termsCopy('zh-CN'), privacyLink: '隐私政策', language: '简体中文', loading: '加载中…', retry: '重试',
    configError: '无法加载公开配置，请重试。', unknownRoute: '页面不存在', dashboard: '账户已登录',
    dashboardBoundary: '业务页面尚未交付', logout: '登出', emailRequired: '请输入邮箱地址', passwordRequired: '请输入账号密码',
    passwordLength: '密码至少需要 8 个字符', passwordMismatch: '请确保两次密码输入一致', codeRequired: '请输入 6 位验证码',
    codeInvalid: '验证码必须是 6 位数字', inviteRequired: '请输入邀请码', emailSent: '发送成功',
    captchaBlocked: '当前配置需要外部验证码授权，本地页面尚未接入，无法继续。', externalPending: 'Telegram 授权入口已保留，外部授权接入后可用。',
    loginFailed: '请求失败', registerFailed: '请求失败', resetFailed: '请求失败',
    required: '必填', optional: '选填', resetSuccess: '重置密码成功,正在返回登录', termsRequired: '请同意服务条款',
  },
  'zh-TW': {
    login: '登录页', loginRequired: '请输入用户名和密码', register: '註冊', forget: '忘記密碼', email: '郵箱', password: '密碼', confirmPassword: '請再次輸入密碼',
    inviteCode: '邀請碼', emailCode: '郵箱驗證碼', sendCode: '傳送', resendIn: '{second} 秒後可重新發送', signIn: '登入', signUp: '註冊',
    resetPassword: '重設密碼', backLogin: '返回登錄', forgotPassword: '忘記密碼', noAccount: '還沒有帳戶？', hasAccount: '已有帳戶？',
    ...termsCopy('zh-TW'), privacyLink: '隱私政策', language: '繁體中文', loading: '載入中…', retry: '重試',
    configError: '無法載入公開設定，請重試。', unknownRoute: '頁面不存在', dashboard: '帳戶已登入',
    dashboardBoundary: '業務頁面尚未交付', logout: '登出', emailRequired: '請輸入電子郵件地址', passwordRequired: '請輸入帳號和密碼',
    passwordLength: '密碼至少需要 8 個字元', passwordMismatch: '請確保兩次密碼輸入一致', codeRequired: '請輸入 6 位驗證碼',
    codeInvalid: '驗證碼必須是 6 位數字', inviteRequired: '請輸入邀請碼', emailSent: '發送成功',
    captchaBlocked: '目前設定需要外部驗證碼授權，本地頁面尚未接入，無法繼續。', externalPending: 'Telegram 授權入口已保留，外部授權接入後即可使用。',
    loginFailed: '請求失敗', registerFailed: '請求失敗', resetFailed: '請求失敗',
    required: '必填', optional: '選填', resetSuccess: '重置密碼成功，正在返回登入', termsRequired: '請同意服務條款',
  },
  'en-US': {
    login: '登录页', loginRequired: '请输入用户名和密码', register: 'Register', forget: 'Forgot password', email: 'Email', password: 'Password', confirmPassword: 'Enter password again',
    inviteCode: 'Invitation Code', emailCode: 'Email verification code', sendCode: 'Send', resendIn: 'Resend available in {second} seconds', signIn: 'Login', signUp: 'Register',
    resetPassword: 'Reset Password', backLogin: 'Back to Login', forgotPassword: 'Forgot password', noAccount: 'No account yet?', hasAccount: 'Already have an account?',
    ...termsCopy('en-US'), privacyLink: 'Privacy Policy', language: 'English', loading: 'Loading…', retry: 'Retry',
    configError: 'Public configuration could not be loaded. Please retry.', unknownRoute: 'Page not found', dashboard: 'Account signed in',
    dashboardBoundary: 'Business pages are not delivered yet', logout: 'Logout', emailRequired: 'Enter email address', passwordRequired: 'Enter account and password',
    passwordLength: 'Password must be at least 8 characters', passwordMismatch: 'Ensure password entries match', codeRequired: 'Enter the 6-digit code',
    codeInvalid: 'Code must contain 6 digits', inviteRequired: 'Enter the invite code', emailSent: 'Sent successfully',
    captchaBlocked: 'External captcha authorization is required but not connected on this local page.', externalPending: 'Telegram authorization is reserved and will work after external integration.',
    loginFailed: 'Request failed', registerFailed: 'Request failed', resetFailed: 'Request failed',
    required: 'Required', optional: 'Optional', resetSuccess: 'Password reset successful, returning to login', termsRequired: 'Please agree to the terms of service',
  },
  'fa-IR': {
    login: '登录页', loginRequired: '请输入用户名和密码', register: 'ثبت‌نام', forget: 'رمز عبور فراموش شده', email: 'ایمیل', password: 'رمز عبور', confirmPassword: 'ورود مجدد رمز عبور',
    inviteCode: 'کد دعوت شما', emailCode: 'کد تایید ایمیل شما', sendCode: 'ارسال', resendIn: '{second} ثانیه دیگر می‌توانید مجدداً ارسال کنید', signIn: 'ورود', signUp: 'ثبت‌نام',
    resetPassword: 'بازنشانی رمز عبور', backLogin: 'بازگشت به صفحه ورود', forgotPassword: 'رمز عبور فراموش شده', noAccount: 'حساب ندارید؟', hasAccount: 'حساب دارید؟',
    ...termsCopy('fa-IR'), privacyLink: 'حریم خصوصی', language: 'فارسی', loading: 'در حال بارگذاری…', retry: 'تلاش مجدد',
    configError: 'بارگیری تنظیمات عمومی ناموفق بود.', unknownRoute: 'صفحه پیدا نشد', dashboard: 'حساب وارد شده است',
    dashboardBoundary: 'صفحات کسب‌وکار هنوز ارائه نشده‌اند', logout: 'خروج', emailRequired: 'آدرس ایمیل را وارد کنید', passwordRequired: 'نام کاربری و رمز عبور را وارد کنید',
    passwordLength: 'رمز عبور باید حداقل ۸ نویسه باشد', passwordMismatch: 'اطمینان حاصل کنید که ورودهای رمز عبور مطابقت دارند', codeRequired: 'کد ۶ رقمی را وارد کنید',
    codeInvalid: 'کد باید ۶ رقم باشد', inviteRequired: 'کد دعوت را وارد کنید', emailSent: 'با موفقیت ارسال شد',
    captchaBlocked: 'پیکربندی فعلی به تأیید کد امنیتی خارجی نیاز دارد، اما صفحه محلی متصل نیست و نمی‌توان ادامه داد.', externalPending: 'ورودی احراز هویت تلگرام حفظ شده و پس از اتصال تأیید خارجی در دسترس خواهد بود.',
    loginFailed: 'درخواست انجام نشد', registerFailed: 'درخواست انجام نشد', resetFailed: 'درخواست انجام نشد',
    required: 'الزامی', optional: 'اختیاری', resetSuccess: 'با موفقیت رمز عبور بازنشانی شد، در حال بازگشت به صفحه ورود', termsRequired: 'لطفاً با شرایط خدمات موافقت کنید',
  },
  'ja-JP': {
    login: '登录页', loginRequired: '请输入用户名和密码', register: '新規登録', forget: 'パスワードをお忘れの方', email: 'E-mail アドレス', password: 'パスワード', confirmPassword: 'パスワードを再入力してください',
    inviteCode: '招待コード', emailCode: '確認コード', sendCode: '送信', resendIn: '{second} 秒後に再送信可能', signIn: 'ログイン', signUp: '新規登録',
    resetPassword: 'パスワードを変更', backLogin: 'ログインページへ戻る', forgotPassword: 'パスワードをお忘れの方', noAccount: 'アカウントをお持ちでないですか？', hasAccount: 'アカウントをお持ちですか？',
    ...termsCopy('ja-JP'), privacyLink: 'プライバシーポリシー', language: '日本語', loading: '読み込み中…', retry: '再試行',
    configError: '公開設定を読み込めません。再試行してください。', unknownRoute: 'ページが見つかりません', dashboard: 'ログイン済み',
    dashboardBoundary: '業務ページはまだ提供されていません', logout: 'ログアウト', emailRequired: 'メールアドレスを入力してください', passwordRequired: 'アカウントとパスワードを入力してください',
    passwordLength: 'パスワードは8文字以上です', passwordMismatch: 'パスワードの入力が一致していることを確認してください', codeRequired: '6桁のコードを入力してください',
    codeInvalid: 'コードは6桁の数字です', inviteRequired: '招待コードを入力してください', emailSent: '送信成功',
    captchaBlocked: '現在の設定では外部認証コードの認可が必要ですが、ローカルページでは未接続のため続行できません。', externalPending: 'Telegram 認証の入口は予約済みで、外部認証の接続後に利用可能です。',
    loginFailed: 'リクエストエラー', registerFailed: 'リクエストエラー', resetFailed: 'リクエストエラー',
    required: '必須', optional: '任意', resetSuccess: 'パスワードのリセットが成功しました。ログインに戻っています', termsRequired: 'ご利用規約に同意してください',
  },
  'vi-VN': {
    login: '登录页', loginRequired: '请输入用户名和密码', register: 'Đăng ký', forget: 'Quên mật khẩu', email: 'E-mail', password: 'Mật khẩu', confirmPassword: 'Nhập lại mật khẩu',
    inviteCode: 'Mã mời', emailCode: 'Mã xác minh mail', sendCode: 'Gửi', resendIn: 'Gửi lại sau {second} giây', signIn: 'Đăng nhập', signUp: 'Đăng ký',
    resetPassword: 'Đặt Lại Mật Khẩu', backLogin: 'Về đăng nhập', forgotPassword: 'Quên mật khẩu', noAccount: 'Chưa có tài khoản?', hasAccount: 'Đã có tài khoản?',
    ...termsCopy('vi-VN'), privacyLink: 'Chính sách riêng tư', language: 'Tiếng Việt', loading: 'Đang tải…', retry: 'Thử lại',
    configError: 'Không thể tải cấu hình công khai. Vui lòng thử lại.', unknownRoute: 'Không tìm thấy trang', dashboard: 'Tài khoản đã đăng nhập',
    dashboardBoundary: 'Trang nghiệp vụ chưa được cung cấp', logout: 'Đăng Xuất', emailRequired: 'Nhập địa chỉ email', passwordRequired: 'Nhập tên đăng nhập và mật khẩu',
    passwordLength: 'Mật khẩu cần ít nhất 8 ký tự', passwordMismatch: 'Đảm bảo hai lần nhập mật khẩu giống nhau', codeRequired: 'Nhập mã 6 chữ số',
    codeInvalid: 'Mã phải gồm 6 chữ số', inviteRequired: 'Nhập mã mời', emailSent: 'Gửi thành công',
    captchaBlocked: 'Cấu hình hiện tại yêu cầu mã xác minh bên ngoài nhưng chưa được kết nối trên trang cục bộ, không thể tiếp tục.', externalPending: 'Mục đăng nhập Telegram đã được giữ lại và sẽ khả dụng sau khi tích hợp xác minh bên ngoài.',
    loginFailed: 'Yêu Cầu Thất Bại', registerFailed: 'Yêu Cầu Thất Bại', resetFailed: 'Yêu Cầu Thất Bại',
    required: 'Bắt buộc', optional: 'Tùy chọn', resetSuccess: 'Đặt lại mật khẩu thành công, đang quay trở lại trang đăng nhập', termsRequired: 'Hãy đồng ý điều khoản dịch vụ',
  },
  'ko-KR': {
    login: '登录页', loginRequired: '请输入用户名和密码', register: '등록하기', forget: '비밀번호를 잊으셨나요', email: '이메일', password: '비밀번호', confirmPassword: '비밀번호를 다시 입력하세요',
    inviteCode: '초청 코드', emailCode: '이메일 확인 코드', sendCode: '보내기', resendIn: '{second} 초 후에 다시 전송 가능', signIn: '로그인', signUp: '등록하기',
    resetPassword: '비밀번호 재설정', backLogin: '로그인 다시하기', forgotPassword: '비밀번호를 잊으셨나요', noAccount: '계정이 없나요?', hasAccount: '계정이 있나요?',
    ...termsCopy('ko-KR'), privacyLink: '개인정보 보호정책', language: '한국어', loading: '불러오는 중…', retry: '다시 시도',
    configError: '공개 설정을 불러오지 못했습니다. 다시 시도하세요.', unknownRoute: '페이지를 찾을 수 없습니다', dashboard: '로그인됨',
    dashboardBoundary: '업무 페이지는 아직 제공되지 않습니다', logout: '로그아웃', emailRequired: '이메일 주소를 입력하세요', passwordRequired: '계정과 비밀번호를 입력하세요',
    passwordLength: '비밀번호는 8자 이상이어야 합니다', passwordMismatch: '비밀번호 입력이 일치하는지 확인하세요', codeRequired: '6자리 코드를 입력하세요',
    codeInvalid: '코드는 6자리 숫자여야 합니다', inviteRequired: '초대 코드를 입력하세요', emailSent: '전송 성공',
    captchaBlocked: '현재 구성에는 외부 캡차 인증이 필요하지만 로컬 페이지에 연결되지 않아 계속할 수 없습니다.', externalPending: 'Telegram 인증 진입점이 예약되어 있으며 외부 인증 연동 후 사용할 수 있습니다.',
    loginFailed: '요청실패', registerFailed: '요청실패', resetFailed: '요청실패',
    required: '필수', optional: '선택 사항', resetSuccess: '비밀번호 재설정 성공, 로그인 페이지로 돌아가는 중', termsRequired: '서비스 약관에 동의해주세요',
  },
  'ru-RU': {
    login: '登录页', loginRequired: '请输入用户名和密码', register: 'Регистрация', forget: 'Забыли пароль', email: 'Email', password: 'Пароль', confirmPassword: 'Введите пароль еще раз',
    inviteCode: 'Код приглашения', emailCode: 'Код подтверждения email', sendCode: 'Отправить', resendIn: 'Повторная отправка через {second} сек.', signIn: 'Войти', signUp: 'Регистрация',
    resetPassword: 'Сброс пароля', backLogin: 'Вернуться к входу', forgotPassword: 'Забыли пароль', noAccount: 'Нет аккаунта?', hasAccount: 'Уже есть аккаунт?',
    ...termsCopy('ru-RU'), privacyLink: 'Политикой конфиденциальности', language: 'Русский', loading: 'Загрузка…', retry: 'Повторить',
    configError: 'Не удалось загрузить общую конфигурацию. Повторите попытку.', unknownRoute: 'Страница не найдена', dashboard: 'Вход выполнен',
    dashboardBoundary: 'Рабочие страницы ещё не предоставлены', logout: 'Выйти', emailRequired: 'Введите адрес email', passwordRequired: 'Введите логин и пароль',
    passwordLength: 'Пароль должен содержать минимум 8 символов', passwordMismatch: 'Убедитесь, что пароли совпадают', codeRequired: 'Введите код из 6 цифр',
    codeInvalid: 'Код должен содержать 6 цифр', inviteRequired: 'Введите код приглашения', emailSent: 'Успешно отправлено',
    captchaBlocked: 'Текущая конфигурация требует внешнюю авторизацию капчи, но локальная страница не подключена, продолжить невозможно.', externalPending: 'Вход через Telegram сохранён и станет доступен после подключения внешней авторизации.',
    loginFailed: 'Запрос не удался', registerFailed: 'Запрос не удался', resetFailed: 'Запрос не удался',
    required: 'Обязательно', optional: 'Необязательно', resetSuccess: 'Пароль успешно сброшен, возврат к входу', termsRequired: 'Пожалуйста, примите условия использования',
  },
}

export const locales = Object.keys(copies) as Locale[]
export const copyFor = (locale: Locale): Copy => copies[locale]
